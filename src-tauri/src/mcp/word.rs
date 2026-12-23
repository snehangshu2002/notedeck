//! Tools for the parts of a Word document: headings, paragraphs, lists, tables and images.

use std::cell::RefCell;

use serde::Deserialize;
use serde_json::{json, Value};

use super::defs::{def, file, version, Def, Does};
use super::files::{read_for_change, save, size_of, MAX_ANSWER};
use super::{args, content, At, Ctx, Level, Part, Reply, R};
use crate::fsutil;
use crate::office_write::word_edit::{self, Block, Change};

/// Larger files are refused before they are read.
const MAX_DOCUMENT: u64 = 50 * 1024 * 1024;

pub fn defs() -> Vec<Def> {
    vec![
        def("read_document", "Read a Word document's parts", Does::Read, read_document,
            "Read the parts of a .docx in order, numbered from 0: headings, paragraphs, list items, tables (with their rows and cells), images and others, each with style and text. Gives the `version` that edit_document_blocks needs. Headers, footers and footnotes are not parts. Long documents come in several answers: go on with `next_offset`.",
            &["path"], file(json!({
                "offset": { "type": "integer", "minimum": 0, "description": "Number of the first part to return" },
                "limit": { "type": "integer", "minimum": 1, "description": "Most parts to return" },
            }))),
        def("edit_document_blocks", "Edit a Word document's parts", Does::Change, edit_document_blocks,
            "Insert, replace, delete and move parts of a .docx, and change its tables. Read it with read_document first. The changes are made one after another, so a number refers to the parts as they are after the changes before it. All are made, or none. New content is Markdown (headings, bold, italic, links, lists, tables, images from the library by paths relative to the document) in the document's own styles; other parts stay exactly as they are. A table may get an empty paragraph next to it, which is a part too. To change only some words, edit_document keeps their formatting better.",
            &["path", "version", "changes"], file(json!({
                "version": version(),
                "changes": { "type": "array", "minItems": 1, "maxItems": 100, "items": {
                    "type": "object", "required": ["action", "index"], "additionalProperties": false,
                    "properties": {
                        "action": { "enum": ["insert", "replace", "delete", "move", "set_cell", "insert_row", "delete_row"],
                            "description": "insert: `markdown` before part `index` (the number of parts means at the end). replace: parts `index` to `end` by `markdown`. delete: parts `index` to `end`. move: parts `index` to `end` to before part `to`. set_cell: `text` of the cell `row`, `column` of table `index`. insert_row: a row before `row` of table `index`, with `cells`. delete_row: row `row` of table `index`." },
                        "index": { "type": "integer", "minimum": 0 },
                        "end": { "type": "integer", "minimum": 0, "description": "Last part of a range (default: `index`)" },
                        "to": { "type": "integer", "minimum": 0 },
                        "markdown": { "type": "string" },
                        "row": { "type": "integer", "minimum": 0, "description": "From 0" },
                        "column": { "type": "integer", "minimum": 0, "description": "Number of the cell in its row, from 0" },
                        "text": { "type": "string", "description": "May use bold, italic and links; a new line starts a new paragraph" },
                        "cells": { "type": "array", "items": { "type": "string" } },
                    },
                } },
            }))),
    ]
}

fn document(ctx: &Ctx, library: &Option<Value>, path: &str, need: Level) -> R<At> {
    let at = ctx.existing(library, path, need)?;
    if at.ext() != "docx" || at.is_dir()? {
        return Err("This tool is for .docx files. read_file gives the text of other documents.".into());
    }
    if size_of(&at)? > MAX_DOCUMENT {
        return Err("The file is larger than 50 MB, too large to read by parts.".into());
    }
    Ok(at)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadDocument {
    library: Option<Value>,
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

fn length(v: &Value) -> usize {
    serde_json::to_string_pretty(v).map_or(0, |s| s.chars().count())
}

/// A part that is too large for an answer on its own, with its texts cut short.
fn shortened(block: &mut Block) -> Value {
    let mut most = 8000;
    loop {
        let cut = |s: &mut String| {
            if let Some((at, _)) = s.char_indices().nth(most) {
                s.truncate(at);
                s.push('…');
            }
        };
        block.text.iter_mut().for_each(cut);
        block.style.iter_mut().for_each(cut);
        if let Some(rows) = &mut block.rows {
            rows.iter_mut().flatten().for_each(cut);
            if most < 20 {
                rows.truncate(rows.len() / 2);
            }
        }
        let mut v = json!(block);
        v["shortened"] = "This part is too long to show whole. read_file gives all of its text.".into();
        if length(&v) < MAX_ANSWER {
            return v;
        }
        most /= 2;
    }
}

fn read_document(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ReadDocument = args(v)?;
    let at = document(ctx, &a.library, &a.path, Level::Read)?;
    let bytes = at.loc.read(&at.rel)?;
    let blocks = word_edit::read(&bytes)?;
    let total = blocks.len();
    let offset = a.offset.unwrap_or(0);
    let mut out = Vec::new();
    let mut used = 0;
    let mut next = None;
    for mut block in blocks.into_iter().skip(offset) {
        let number = block.number;
        let mut v = json!(block);
        if length(&v) >= MAX_ANSWER {
            v = shortened(&mut block);
        }
        // Each line of it is indented further inside the answer.
        let size = length(&v) + serde_json::to_string_pretty(&v).map_or(0, |s| 4 * s.lines().count());
        if out.len() >= a.limit.unwrap_or(usize::MAX) || !out.is_empty() && used + size > MAX_ANSWER {
            next = Some(number);
            break;
        }
        used += size;
        out.push(v);
    }
    let mut answer = json!({ "library": at.root, "path": at.rel, "version": fsutil::version(&bytes), "total_parts": total, "parts": out });
    if let Some(next) = next {
        answer["next_offset"] = next.into();
    }
    Ok(Reply::json(&answer))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditBlocks {
    library: Option<Value>,
    path: String,
    version: String,
    changes: Vec<Change>,
}

fn edit_document_blocks(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditBlocks = args(v)?;
    let at = document(ctx, &a.library, &a.path, Level::Write)?;
    let bytes = read_for_change(ctx, &at, &a.version)?;
    let folder = at.rel.rsplit_once('/').map_or("", |(p, _)| p);
    let missing = RefCell::new(Vec::new());
    let images = |src: &str| {
        let bytes = content::picture(ctx, at.root, folder, src);
        if bytes.is_none() && !missing.borrow().iter().any(|m| m == src) {
            missing.borrow_mut().push(src.to_string());
        }
        bytes
    };
    let (new, parts) = word_edit::edit(&bytes, &a.changes, &images)?;
    let mut answer = save(ctx, &at, &new, &a.version)?;
    answer["total_parts"] = parts.into();
    let mut reply = Reply::json(&answer);
    let missing = missing.into_inner();
    if !missing.is_empty() {
        reply.parts.push(Part::Text(format!("These images could not be put in: {}", missing.join(", "))));
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::tests::Libs;
    use super::*;

    fn put(l: &Libs, rel: &str, markdown: &str) -> String {
        let bytes = crate::office_write::docx("", markdown, &|_| None).unwrap();
        let path = l.dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &bytes).unwrap();
        fsutil::version(&bytes)
    }

    fn edit(library: u32, path: &str, version: &str) -> Value {
        json!({ "library": library, "path": path, "version": version, "changes": [{ "action": "insert", "index": 0, "markdown": "new" }] })
    }

    #[test]
    fn a_document_is_read_and_changed_from_its_version() {
        let l = Libs::new("mcp-word");
        let v = put(&l, "one/a.docx", "# Head\n\nBody");
        let read = l.ok("read_document", json!({ "library": 1, "path": "a.docx" }));
        assert_eq!((read["version"].as_str(), read["total_parts"].as_u64(), read["parts"][0]["type"].as_str()), (Some(v.as_str()), Some(2), Some("heading")));
        let saved = l.ok("edit_document_blocks", edit(1, "a.docx", &v));
        assert_eq!(saved["total_parts"], 3);
        let now = l.ok("read_document", json!({ "library": 1, "path": "a.docx", "offset": 1, "limit": 1 }));
        assert_eq!((now["version"] == saved["version"], now["parts"][0]["text"].as_str(), now["next_offset"].as_u64()), (true, Some("Head"), Some(2)));
        assert!(l.err("edit_document_blocks", edit(1, "a.docx", &v)).contains("has changed"));
        // What was there is kept.
        assert_eq!(l.ok("list_versions", json!({ "library": 1, "path": "a.docx" }))["earlier_versions"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn long_documents_come_in_parts() {
        let l = Libs::new("mcp-word-long");
        let text = format!("{}\n\n{}", vec!["word ".repeat(400); 60].join("\n\n"), "x".repeat(100_000));
        put(&l, "one/a.docx", &text);
        let (mut offset, mut seen) = (0, 0);
        loop {
            let r = l.call("read_document", json!({ "library": 1, "path": "a.docx", "offset": offset }));
            let Part::Text(t) = &r.parts[0] else { panic!() };
            assert!(!r.error && t.chars().count() <= MAX_ANSWER + 1000, "{}", t.chars().count());
            let v: Value = serde_json::from_str(t).unwrap();
            seen += v["parts"].as_array().unwrap().len();
            match v["next_offset"].as_u64() {
                Some(n) => offset = n,
                None => break,
            }
        }
        assert_eq!(seen, 61);
    }

    #[test]
    fn closed_libraries_unsaved_text_and_other_files_are_refused() {
        let mut l = Libs::new("mcp-word-closed");
        let v = put(&l, "two/b.docx", "b");
        put(&l, "three/c.docx", "secretword");
        put(&l, "one/private/d.docx", "secretword");
        l.ok("read_document", json!({ "library": 2, "path": "b.docx" }));
        assert!(l.err("edit_document_blocks", edit(2, "b.docx", &v)).contains("reading only"));
        for args in [json!({ "library": 3, "path": "c.docx" }), json!({ "library": 1, "path": "private/d.docx" }), json!({ "library": 1, "path": "../three/c.docx" })] {
            assert!(!l.err("read_document", args).contains("secretword"));
        }
        l.write("one/n.md", "x");
        assert!(l.err("read_document", json!({ "library": 1, "path": "n.md" })).contains(".docx"));
        assert!(l.err("read_document", json!({ "library": 1, "path": "gone.docx" })).contains("no"));
        l.write("one/bad.docx", "rubbish");
        assert!(l.err("read_document", json!({ "library": 1, "path": "bad.docx" })).contains("Not a valid"));
        assert!(l.err("read_document", json!({ "library": 1, "path": "bad.docx", "x": 1 })).contains("Wrong arguments"));
        let v = put(&l, "one/a.docx", "a");
        l.unsaved.insert(l.dir.join("one/a.docx"));
        assert!(l.err("edit_document_blocks", edit(1, "a.docx", &v)).contains("unsaved"));
    }

    #[test]
    fn images_come_only_from_where_the_client_may_read() {
        let l = Libs::new("mcp-word-images");
        let v = put(&l, "one/a.docx", "a");
        let png = [137u8, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0];
        fs::write(l.dir.join("one/ok.png"), png).unwrap();
        fs::write(l.dir.join("one/private/no.png"), png).unwrap();
        let r = l.call("edit_document_blocks", json!({ "library": 1, "path": "a.docx", "version": v,
            "changes": [{ "action": "insert", "index": 0, "markdown": "![a](ok.png)\n\n![b](private/no.png)" }] }));
        let Part::Text(t) = &r.parts[1] else { panic!("{r:?}") };
        assert!(t.contains("private/no.png") && !t.contains("ok.png"), "{t}");
    }
}
