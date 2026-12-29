//! Folder tree scanning, file kinds and file operations.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::state::to_rel;

pub use notedeck_types::Node;

/// File category, used by the UI to choose a viewer and by the indexer.
pub fn kind_of(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    notedeck_types::kind_of_ext(&ext)
}

/// Whether NoteDeck has an editor for this file (`EDITABLE`).
pub fn is_editable(path: &Path) -> bool {
    notedeck_types::EDITABLE.contains(&kind_of(path))
}

pub fn is_hidden(name: &str) -> bool {
    name.starts_with('.') || name.starts_with("~$")
}

/// Folders of tools and build output: never notes, and often huge. Hidden names count too.
pub fn is_ignored_dir(name: &str) -> bool {
    is_hidden(name)
        || matches!(
            name,
            "node_modules" | "target" | ".venv" | "venv" | "dist" | "build" | "__pycache__" | ".cache" | ".next"
        )
}

/// True for entries the app doesn't list, index or watch: hidden ones and ignored folders
/// (a plain file called `build` is kept).
pub fn is_skipped(path: &Path, name: &str) -> bool {
    is_hidden(name) || (is_ignored_dir(name) && path.is_dir())
}

fn mtime(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn stamp(path: &Path) -> Option<(i64, i64)> {
    let m = fs::metadata(path).ok()?;
    Some((mtime(&m), m.len() as i64))
}

/// A file or folder whose relative path contains every search term.
#[derive(Debug, Clone, PartialEq)]
pub struct NameMatch {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub kind: &'static str,
    /// Lower is better: matches in the name beat matches only in the folder path,
    /// then shorter names win.
    pub rank: (u8, usize),
}

/// Walk `root` (skipping what `tree` skips) and return the best `limit` entries whose
/// lower-cased relative path contains all `terms` (already lower-cased).
pub fn name_matches(root: &Path, terms: &[String], limit: usize) -> Vec<NameMatch> {
    if terms.is_empty() || limit == 0 {
        return vec![];
    }
    let walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .max_depth(65)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_skipped(e.path(), &e.file_name().to_string_lossy()));
    let mut out: Vec<NameMatch> = Vec::new();
    for entry in walker.filter_map(|e| e.ok()) {
        if entry.depth() == 0 {
            continue;
        }
        let Some(rel) = to_rel(root, entry.path()) else { continue };
        let hay = rel.to_lowercase();
        if !terms.iter().all(|t| hay.contains(t.as_str())) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lname = name.to_lowercase();
        let in_name = terms.iter().all(|t| lname.contains(t.as_str()));
        // Follow a symlink's target for is_dir, as `tree` does with fs::metadata.
        let is_dir = fs::metadata(entry.path()).map(|m| m.is_dir()).unwrap_or(false);
        out.push(NameMatch {
            kind: if is_dir { "folder" } else { kind_of(entry.path()) },
            rank: (if in_name { 0 } else { 1 }, name.chars().count()),
            name,
            path: rel,
            is_dir,
        });
    }
    out.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| natural_key(&a.path).cmp(&natural_key(&b.path))));
    out.truncate(limit);
    out
}

/// Recursively list a directory, folders first, `is_skipped` entries left out.
pub fn tree(root: &Path, dir: &Path, depth: usize) -> Vec<Node> {
    let Ok(entries) = fs::read_dir(dir) else { return vec![] };
    let mut nodes: Vec<Node> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            if is_skipped(&path, &name) {
                return None;
            }
            let meta = fs::metadata(&path).ok()?;
            let is_dir = meta.is_dir();
            let rel = to_rel(root, &path)?;
            let children = if is_dir && depth < 64 {
                Some(tree(root, &path, depth + 1))
            } else {
                None
            };
            Some(Node {
                kind: if is_dir { "folder" } else { kind_of(&path) }.to_string(),
                name,
                path: rel,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified: mtime(&meta),
                children,
            })
        })
        .collect();
    sort_nodes(&mut nodes);
    nodes
}

/// Folders first, then natural name order (as the sidebar shows them).
pub fn sort_nodes(nodes: &mut [Node]) {
    nodes.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| natural_key(&a.name).cmp(&natural_key(&b.name)))
    });
}

#[derive(Debug, Eq, PartialEq)]
enum NaturalPart {
    Text(String),
    Number { stripped: String, orig_len: usize },
}

impl Ord for NaturalPart {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (NaturalPart::Text(a), NaturalPart::Text(b)) => a.cmp(b),
            (
                NaturalPart::Number { stripped: sa, orig_len: la },
                NaturalPart::Number { stripped: sb, orig_len: lb },
            ) => sa
                .len()
                .cmp(&sb.len())
                .then_with(|| sa.cmp(sb))
                .then_with(|| la.cmp(lb)),
            (NaturalPart::Number { .. }, NaturalPart::Text(_)) => Ordering::Less,
            (NaturalPart::Text(_), NaturalPart::Number { .. }) => Ordering::Greater,
        }
    }
}

impl PartialOrd for NaturalPart {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn natural_key(s: &str) -> Vec<NaturalPart> {
    let mut parts = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut run = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    run.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            let orig_len = run.len();
            let stripped = run.trim_start_matches('0').to_string();
            parts.push(NaturalPart::Number { stripped, orig_len });
        } else {
            let mut text = String::new();
            while let Some(&t) = chars.peek() {
                if !t.is_ascii_digit() {
                    for lc in t.to_lowercase() {
                        text.push(lc);
                    }
                    chars.next();
                } else {
                    break;
                }
            }
            parts.push(NaturalPart::Text(text));
        }
    }
    parts
}

/// Validate a single file/folder name typed by the user.
pub fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        return Err("Name cannot be empty".into());
    }
    if name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()) {
        return Err("Name contains characters not allowed in file names: / \\ : * ? \" < > |".into());
    }
    if cfg!(windows) && refused_by_windows(name) {
        return Err("Windows does not allow this name.".into());
    }
    Ok(name.to_string())
}

/// Device names, with any extension, and a dot at the end, which Windows drops.
pub fn refused_by_windows(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']));
    name.ends_with('.') || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

/// Whether two paths that both exist are one entry, written with different upper and lower case.
/// Only so on file systems that ignore case: elsewhere `note.md` and `Note.md` are two files.
pub fn is_same_entry(a: &Path, b: &Path) -> bool {
    if a.to_string_lossy().to_lowercase() != b.to_string_lossy().to_lowercase() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let id = |p: &Path| p.symlink_metadata().map(|m| (m.dev(), m.ino())).ok();
        id(a).is_some() && id(a) == id(b)
    }
    #[cfg(not(unix))]
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Return `dir/name`, or `dir/name (2).ext` etc. if it already exists.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 2.. {
        let c = dir.join(format!("{stem} ({i}){ext}"));
        if !c.exists() {
            return c;
        }
    }
    unreachable!()
}

/// Copying or moving a folder into itself would never end.
pub fn check_not_into_itself(src: &Path, dest_dir: &Path) -> Result<(), String> {
    match (src.canonicalize(), dest_dir.canonicalize()) {
        (Ok(s), Ok(d)) if s.is_dir() && d.starts_with(&s) => Err("Cannot copy or move a folder into itself".into()),
        _ => Ok(()),
    }
}

pub fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(src, dst).map(|_| ())
    }
}

/// Move, falling back to copy + delete when crossing file systems.
pub fn move_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    copy_recursive(src, dst)?;
    if src.is_dir() {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    }
}

pub fn note_template(kind: &str, title: &str) -> (&'static str, String) {
    match kind {
        "html" => (
            "html",
            format!(
                "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>{title}</title>\n<style>\n  body {{ font-family: system-ui, sans-serif; max-width: 760px; margin: 2rem auto; padding: 0 1rem; line-height: 1.6; }}\n</style>\n</head>\n<body>\n<h1>{title}</h1>\n<p></p>\n</body>\n</html>\n"
            ),
        ),
        // A Markdown note that opens as a page, with an empty title to type into.
        "page" => ("md", "---\neditor: page\n---\n\n# \n\n".to_string()),
        "txt" => ("txt", String::new()),
        "canvas" => (
            "canvas",
            "{\n  \"version\": 1,\n  \"background\": \"dots\",\n  \"items\": []\n}\n".to_string(),
        ),
        "ipynb" => (
            "ipynb",
            serde_json::to_string_pretty(&serde_json::json!({
                "cells": [
                    {
                        "cell_type": "code",
                        "execution_count": null,
                        "id": uuid::Uuid::new_v4().to_string(),
                        "metadata": {},
                        "outputs": [],
                        "source": []
                    }
                ],
                "metadata": {
                    "kernelspec": {
                        "display_name": "Python 3",
                        "language": "python",
                        "name": "python3"
                    },
                    "language_info": {
                        "name": "python"
                    }
                },
                "nbformat": 4,
                "nbformat_minor": 5
            }))
            .unwrap_or_default()
                + "\n",
        ),
        k if k == "tex" || k.starts_with("tex-") => ("tex", latex_template(k, &escape_latex(title))),
        _ => ("md", format!("# {title}\n\n")),
    }
}

/// Escape LaTeX's special characters so a note name can be used as a title.
pub fn escape_latex(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '&' | '%' | '$' | '#' | '_' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            _ => out.push(c),
        }
    }
    out
}

/// Starter documents for "New note → LaTeX". `kind` is `tex` (article) or `tex-<template>`.
fn latex_template(kind: &str, title: &str) -> String {
    match kind {
        "tex-notes" => format!(
            r"\documentclass[11pt]{{article}}
\usepackage[margin=2.5cm]{{geometry}}
\usepackage{{amsmath, amssymb, amsthm}}
\usepackage{{hyperref}}

\newtheorem{{theorem}}{{Theorem}}[section]
\newtheorem{{lemma}}[theorem]{{Lemma}}
\theoremstyle{{definition}}
\newtheorem{{definition}}[theorem]{{Definition}}
\newtheorem*{{example}}{{Example}}

\title{{{title}}}
\author{{}}
\date{{\today}}

\begin{{document}}
\maketitle

\section{{Introduction}}

\begin{{definition}}
A \emph{{term}} is \dots
\end{{definition}}

\begin{{theorem}}
For all $n \ge 1$,
\begin{{equation}}
  \sum_{{k=1}}^{{n}} k = \frac{{n(n+1)}}{{2}}.
\end{{equation}}
\end{{theorem}}

\begin{{proof}}
By induction on $n$.
\end{{proof}}

\end{{document}}
"
        ),
        "tex-beamer" => format!(
            r"\documentclass{{beamer}}
\usetheme{{Madrid}}

\title{{{title}}}
\author{{}}
\date{{\today}}

\begin{{document}}

\begin{{frame}}
  \titlepage
\end{{frame}}

\begin{{frame}}{{First slide}}
  \begin{{itemize}}
    \item First point
    \item Second point
  \end{{itemize}}
\end{{frame}}

\end{{document}}
"
        ),
        "tex-letter" => format!(
            r"\documentclass[11pt]{{letter}}
\usepackage[margin=2.5cm]{{geometry}}

\signature{{Your Name}}
\address{{Street \\ City}}

\begin{{document}}

\begin{{letter}}{{Recipient \\ Address}}
\opening{{Dear Sir or Madam,}}

% {title}
Write your letter here.

\closing{{Yours faithfully,}}
\end{{letter}}

\end{{document}}
"
        ),
        _ => format!(
            r"\documentclass[11pt]{{article}}
\usepackage[margin=2.5cm]{{geometry}}
\usepackage{{amsmath, amssymb}}
\usepackage{{graphicx}}
\usepackage{{hyperref}}

\title{{{title}}}
\author{{}}
\date{{\today}}

\begin{{document}}
\maketitle

\section{{Introduction}}

Write here. Inline math: $e^{{i\pi}} + 1 = 0$.

\end{{document}}
"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_cannot_go_into_itself() {
        let dir = crate::fsutil::tests::temp_dir("into-itself");
        fs::create_dir_all(dir.join("a/sub")).unwrap();
        fs::create_dir_all(dir.join("ab")).unwrap();
        fs::write(dir.join("a/f"), "x").unwrap();
        for dest in ["a", "a/sub", "ab/../a/sub"] {
            assert!(check_not_into_itself(&dir.join("a"), &dir.join(dest)).is_err(), "{dest}");
        }
        assert!(check_not_into_itself(&dir.join("a"), &dir.join("ab")).is_ok());
        assert!(check_not_into_itself(&dir.join("a/f"), &dir.join("a")).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_differ_in_case_are_different_files() {
        let dir = crate::fsutil::tests::temp_dir("case");
        let (a, b) = (dir.join("note.md"), dir.join("Note.md"));
        fs::write(&a, "a").unwrap();
        assert!(!is_same_entry(&a, &b), "the other doesn't exist");
        fs::write(&b, "b").unwrap();
        assert!(!is_same_entry(&a, &b), "a rename would destroy one of them");
        assert!(is_same_entry(&a, &a));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn latex_files_have_their_own_kind() {
        assert_eq!(kind_of(Path::new("a/Thesis.TEX")), "latex");
        assert_eq!(kind_of(Path::new("x.ltx")), "latex");
        assert_eq!(kind_of(Path::new("refs.bib")), "text");
        assert_eq!(kind_of(Path::new("style.sty")), "text");
    }

    #[test]
    fn ipynb_files_have_notebook_kind() {
        assert_eq!(kind_of(Path::new("x.ipynb")), "notebook");
        assert_eq!(kind_of(Path::new("dir/Demo.IPYNB")), "notebook");
    }

    #[test]
    fn canvas_files_have_canvas_kind_and_template() {
        assert_eq!(kind_of(Path::new("board.canvas")), "canvas");
        assert_eq!(kind_of(Path::new("dir/Ideas.CANVAS")), "canvas");
        assert!(is_editable(Path::new("board.canvas")));
        let (ext, body) = note_template("canvas", "Ideas");
        assert_eq!(ext, "canvas");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["background"], "dots");
        assert_eq!(v["items"].as_array().map(|a| a.len()), Some(0));
    }

    #[test]
    fn latex_templates_escape_title_and_compile_shape() {
        assert_eq!(escape_latex(r"50% & $x_1$ #1 {a} ~^\"), r"50\% \& \$x\_1\$ \#1 \{a\} \textasciitilde{}\textasciicircum{}\textbackslash{}");
        for kind in ["tex", "tex-notes", "tex-beamer", "tex-letter"] {
            let (ext, body) = note_template(kind, "A & B");
            assert_eq!(ext, "tex");
            assert!(body.starts_with("\\documentclass"), "{kind}");
            assert!(body.contains("\\begin{document}") && body.contains("\\end{document}"), "{kind}");
            assert!(body.contains("A \\& B"), "{kind}");
        }
    }

    #[test]
    fn a_new_page_is_markdown_that_opens_as_one() {
        let (ext, body) = note_template("page", "Untitled");
        assert_eq!(ext, "md");
        assert_eq!(body, "---\neditor: page\n---\n\n# \n\n");
        assert!(notedeck_types::page::is_page(&body));
        assert!(!notedeck_types::page::is_page(&note_template("md", "Untitled").1));
    }

    #[test]
    fn natural_key_sorts_numbers_case_insensitively_without_overflow() {
        let mut names = vec![
            "Note 10.md",
            "note 2.md",
            "Note 1.md",
            "Note 100.md",
            "Note 02.md",
            "alpha.md",
        ];
        names.sort_by(|a, b| natural_key(a).cmp(&natural_key(b)));
        assert_eq!(
            names,
            vec!["alpha.md", "Note 1.md", "note 2.md", "Note 02.md", "Note 10.md", "Note 100.md"]
        );

        let huge_a = format!("item {}.md", "9".repeat(80));
        let huge_b = format!("item 1{}.md", "0".repeat(80));
        assert!(natural_key(&huge_a) < natural_key(&huge_b));
    }

    #[test]
    fn names_that_windows_refuses() {
        for bad in ["con", "NUL.md", "Com1.txt", "lpt9", "notes."] {
            assert!(refused_by_windows(bad), "{bad}");
        }
        for ok in ["console.md", "COM10.md", "com.md", "auxiliary", ".hidden", "a.b"] {
            assert!(!refused_by_windows(ok), "{ok}");
        }
    }
}
