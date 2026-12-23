//! Tools for files that are more than text: Word, PowerPoint, PDF, spreadsheets, notebooks.

use std::fmt::Write;

use notedeck_types::{SheetCell, SheetEdit};
use serde::Deserialize;
use serde_json::{json, Value};

use super::files::{create, part_of, read_for_change, replace, save, TextEdit};
use super::{args, At, Ctx, Level, Reply, R};
use crate::office_write::{self, Replace};
use crate::{fsutil, notebook, sheets};

const MAX_PICTURE: u64 = 20 * 1024 * 1024;
/// Longest output of one notebook cell in an answer, in characters.
const MAX_OUTPUT: usize = 4000;
const DEFAULT_ROWS: usize = 200;

// ------------------------------------------------------------------ documents

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateDocument {
    library: Option<Value>,
    path: String,
    markdown: String,
    title: Option<String>,
}

/// Library path of an image that a document in `folder` names, or `None` if it isn't one there.
fn picture_path(folder: &str, src: &str) -> Option<String> {
    let src = percent_encoding::percent_decode_str(src).decode_utf8().ok()?;
    let src = src.split(['?', '#']).next()?.replace('\\', "/");
    if src.contains(':') {
        return None; // on the web, embedded, or an absolute Windows path
    }
    let mut parts: Vec<&str> = if src.starts_with('/') { vec![] } else { folder.split('/').filter(|p| !p.is_empty()).collect() };
    for p in src.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// Bytes of an image that a document in `folder` of library `root` names, if a client may read it.
pub(super) fn picture(ctx: &Ctx, root: u32, folder: &str, src: &str) -> Option<Vec<u8>> {
    let pic = ctx.at_root(root, &picture_path(folder, src)?, Level::Read).ok()?;
    if super::files::size_of(&pic).ok()? > MAX_PICTURE {
        return None;
    }
    pic.loc.read(&pic.rel).ok()
}

pub fn create_document(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: CreateDocument = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    if at.exists()? {
        return Err(format!("\u{201c}{}\u{201d} already exists. Choose another name.", at.rel));
    }
    let stem = at.name().rsplit_once('.').map_or(at.name(), |(s, _)| s).to_string();
    let title = a.title.filter(|t| !t.trim().is_empty()).unwrap_or(stem);
    let folder = at.rel.rsplit_once('/').map_or("", |(p, _)| p);
    let missing = std::cell::RefCell::new(Vec::new());
    let images = |src: &str| -> Option<Vec<u8>> {
        let bytes = picture(ctx, at.root, folder, src);
        if bytes.is_none() && !missing.borrow().iter().any(|m| m == src) {
            missing.borrow_mut().push(src.to_string());
        }
        bytes
    };
    let bytes = match at.ext().as_str() {
        "docx" => office_write::docx(&title, &a.markdown, &images)?,
        "pptx" => office_write::pptx(&title, &a.markdown, &images)?,
        "pdf" => {
            let options = office_write::PdfOptions {
                // TeX in a formula could read files outside the libraries.
                typeset_math: ctx.config.mcp_run_code,
                engine_setting: &ctx.config.latex_engine,
                cache_dir: &ctx.state.cache_dir,
            };
            office_write::pdf(&title, &a.markdown, &images, options)?
        }
        _ => return Err("The path has to end in .docx, .pptx or .pdf. For text files use create_file.".into()),
    };
    let mut reply = create(ctx, &at, &bytes)?;
    let missing = missing.into_inner();
    if !missing.is_empty() {
        reply.parts.push(super::Part::Text(format!("These images could not be put in: {}", missing.join(", "))));
    }
    Ok(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditDocument {
    library: Option<Value>,
    path: String,
    version: String,
    edits: Vec<TextEdit>,
}

pub fn edit_document(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditDocument = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    if !matches!(at.kind(), "docx" | "pptx") {
        return Err("Only .docx and .pptx files can be edited this way.".into());
    }
    let bytes = read_for_change(ctx, &at, &a.version)?;
    let edits: Vec<Replace> = a.edits.into_iter().map(|e| Replace { old: e.old_text, new: e.new_text, all: e.replace_all }).collect();
    let (new, _) = office_write::replace_text(&at.ext(), &bytes, &edits)?;
    replace(ctx, &at, &new, &a.version)
}

// ------------------------------------------------------------------ sheets

/// A cell value as a client gives it, as the editor would have it typed.
fn typed(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSheet {
    name: Option<String>,
    rows: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSheet {
    library: Option<Value>,
    path: String,
    sheets: Vec<NewSheet>,
}

fn check_cell(r: usize, c: usize) -> R<()> {
    if r >= sheets::MAX_ROWS || c >= sheets::MAX_COLS {
        return Err("The cell is outside the largest sheet Excel allows.".into());
    }
    Ok(())
}

pub fn create_sheet(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: CreateSheet = args(v)?;
    let at = ctx.at(&a.library, &a.path, Level::Write)?;
    let ext = at.ext();
    let start = match ext.as_str() {
        "csv" | "tsv" if a.sheets.len() == 1 => Vec::new(),
        "csv" | "tsv" => return Err("A .csv or .tsv file holds exactly one sheet.".into()),
        "xlsx" if !a.sheets.is_empty() => {
            let mut wb = umya_spreadsheet::new_file_empty_worksheet();
            for (i, s) in a.sheets.iter().enumerate() {
                let name = sheet_name(s, i);
                // Excel's own rules: it repairs or refuses files that break them.
                if name.is_empty() || name.chars().count() > 31 || name.contains(['\\', '/', '?', '*', '[', ']', ':']) || name.chars().any(char::is_control) || name.starts_with('\'') || name.ends_with('\'') {
                    return Err(format!("\u{201c}{name}\u{201d} can't be the name of a sheet: up to 31 characters, without \\ / ? * [ ] : or a quote at the ends."));
                }
                if a.sheets[..i].iter().enumerate().any(|(j, other)| sheet_name(other, j).eq_ignore_ascii_case(&name)) {
                    return Err(format!("Two sheets are called \u{201c}{name}\u{201d}."));
                }
                wb.new_sheet(name).map_err(|e| format!("Cannot add the sheet: {e}"))?;
            }
            let mut out = Vec::new();
            umya_spreadsheet::writer::xlsx::write_writer(&wb, &mut out).map_err(|e| format!("Cannot make the spreadsheet: {e}"))?;
            out
        }
        _ => return Err("The path has to end in .xlsx, .csv or .tsv, with at least one sheet.".into()),
    };
    let mut edits = Vec::new();
    for (i, s) in a.sheets.iter().enumerate() {
        for (r, row) in s.rows.iter().enumerate() {
            for (c, value) in row.iter().enumerate() {
                check_cell(r, c)?;
                let value = typed(value);
                // In text formats an empty cell still holds its column.
                if !value.is_empty() || ext != "xlsx" {
                    edits.push(SheetEdit { sheet: sheet_name(s, i), r, c, value });
                }
            }
        }
    }
    let bytes = sheets::apply_edits(std::path::Path::new(&at.rel), &start, &edits)?;
    create(ctx, &at, &bytes)
}

fn sheet_name(s: &NewSheet, i: usize) -> String {
    s.name.clone().unwrap_or_else(|| format!("Sheet{}", i + 1))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadSheet {
    library: Option<Value>,
    path: String,
    sheet: Option<String>,
    range: Option<String>,
}

fn column(mut c: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    out.iter().rev().map(|b| *b as char).collect()
}

/// Longest table in one answer, in bytes.
const MAX_GRID: usize = 50_000;

/// Rows as tab-separated text with row numbers and column letters. A formula without a result
/// is shown itself. The second value is the first row that did not fit.
fn grid(cells: &[SheetCell], rows: (usize, usize), cols: (usize, usize)) -> (String, Option<usize>) {
    let mut out = String::from("row");
    (cols.0..=cols.1).for_each(|c| out.extend(["\t", &column(c)]));
    out.push('\n');
    let mut cells = cells.iter().peekable();
    for r in rows.0..=rows.1 {
        let mut line = (r + 1).to_string();
        let mut any = false;
        let mut at = cols.0;
        while let Some(cell) = cells.next_if(|c| c.r == r) {
            (at..=cell.c).for_each(|_| line.push('\t'));
            at = cell.c + 1;
            any = true;
            match &cell.formula {
                Some(f) if cell.value.is_empty() => line.extend(["=", f]),
                _ => line.push_str(&cell.value.replace('\t', " ").replace("\r\n", "\\n").replace(['\n', '\r'], "\\n")),
            }
        }
        if any {
            if r > rows.0 && out.len() + line.len() > MAX_GRID {
                return (out, Some(r));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    (out, None)
}

const NOT_CALCULATED: &str = "NoteDeck does not calculate formulas. Their results are from the last time a spreadsheet program saved the file, and can be out of date. A cell that shows a formula has no result yet.";

pub fn read_sheet(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: ReadSheet = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    need_sheet(&at)?;
    let version = fsutil::version(&at.loc.read(&at.rel)?);
    let book = ctx.sheets.get(&at.loc.local_file(&at.rel)?)?;
    let (named, from, to) = match &a.range {
        Some(r) => sheets::parse_sheet_range_spec(r)
            .map_err(|e| format!("{e}. Give a range such as A1:F50, with at most {} rows and {} columns.", sheets::MAX_WINDOW_ROWS, sheets::MAX_WINDOW_COLS))?,
        None => (None, (0, 0), (DEFAULT_ROWS - 1, sheets::MAX_WINDOW_COLS - 1)),
    };
    let index = match a.sheet.or(named) {
        Some(name) => book.sheets.iter().position(|s| s.name == name).ok_or_else(|| {
            let names: Vec<&str> = book.sheets.iter().map(|s| s.name.as_str()).collect();
            format!("There is no sheet \u{201c}{name}\u{201d}. Sheets: {}", names.join(", "))
        })?,
        None => 0,
    };
    let sheet = book.sheet(index)?;
    let last = (to.0.min(sheet.rows.saturating_sub(1)), to.1.min(sheet.cols.saturating_sub(1)));
    let cells = sheet.window(from.0..last.0 + 1, from.1..last.1 + 1);
    let formulas: serde_json::Map<String, Value> = cells
        .iter()
        .filter_map(|c| Some((format!("{}{}", column(c.c), c.r + 1), format!("={}", c.formula.as_ref()?).into())))
        .take(500)
        .collect();
    let mut facts = json!({
        "library": at.root,
        "path": at.rel,
        "version": version,
        "writable": book.writable,
        "sheets": book.sheets.iter().map(|s| json!({ "name": s.name, "rows": s.rows, "columns": s.cols })).collect::<Vec<_>>(),
        "sheet": sheet.name,
    });
    if !formulas.is_empty() {
        facts["formulas"] = formulas.into();
        facts["about_formulas"] = NOT_CALCULATED.into();
    }
    if from.0 > last.0 || from.1 > last.1 {
        facts["note"] = "There are no cells in this range.".into();
        return Ok(Reply::json(&facts));
    }
    let (text, cut) = grid(&cells, (from.0, last.0), (from.1, last.1));
    // Reading on in big steps goes to the end of the sheet; a small range was all that was wanted.
    let more = last.0 + 1 < sheet.rows && last.0 + 1 - from.0 >= DEFAULT_ROWS;
    if let Some(next) = cut.or(more.then_some(last.0 + 1)) {
        let end = (next + DEFAULT_ROWS - 1).min(sheet.rows - 1).min(if more { usize::MAX } else { last.0 });
        facts["next_range"] = format!("{}{}:{}{}", column(from.1), next + 1, column(last.1), end + 1).into();
    }
    Ok(Reply::text(&facts, text))
}

fn need_sheet(at: &At) -> R<()> {
    if at.kind() != "sheet" {
        return Err("This is not a spreadsheet.".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellEdit {
    cell: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditSheet {
    library: Option<Value>,
    path: String,
    version: String,
    sheet: Option<String>,
    cells: Vec<CellEdit>,
}

pub fn edit_sheet(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditSheet = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    need_sheet(&at)?;
    let bytes = read_for_change(ctx, &at, &a.version)?;
    let sheet = match a.sheet {
        Some(s) => s,
        None => ctx.sheets.get(&at.loc.local_file(&at.rel)?)?.sheet(0)?.name.clone(),
    };
    let mut edits = Vec::new();
    for e in &a.cells {
        let (named, from, to) = sheets::parse_sheet_range_spec(&e.cell)?;
        if e.cell.trim().is_empty() || from != to {
            return Err(format!("\u{201c}{}\u{201d} is not one cell.", e.cell));
        }
        check_cell(from.0, from.1)?;
        edits.push(SheetEdit { sheet: named.unwrap_or_else(|| sheet.clone()), r: from.0, c: from.1, value: typed(&e.value) });
    }
    let new = sheets::apply_edits(std::path::Path::new(&at.rel), &bytes, &edits)?;
    let mut answer = save(ctx, &at, &new, &a.version)?;
    let has_formulas = |b: std::sync::Arc<sheets::Book>| b.sheets.iter().any(|s| s.cells.values().flatten().any(|c| c.formula.is_some()));
    if at.loc.local_file(&at.rel).and_then(|p| ctx.sheets.get(&p)).is_ok_and(has_formulas) {
        answer["about_formulas"] = NOT_CALCULATED.into();
    }
    Ok(Reply::json(&answer))
}

// ------------------------------------------------------------------ notebooks

/// nbformat allows a text to be one string or a list of lines.
fn joined(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

fn short(text: &str) -> String {
    match text.char_indices().nth(MAX_OUTPUT) {
        Some((i, _)) => format!("{}\n[cut]", &text[..i]),
        None => text.to_string(),
    }
}

/// A cell's outputs as text. Pictures and pages are only named.
fn outputs(cell: &Value) -> String {
    let mut out = String::new();
    for o in cell["outputs"].as_array().into_iter().flatten() {
        let text = match o["output_type"].as_str() {
            Some("stream") => joined(&o["text"]),
            Some("error") => format!("{}: {}", joined(&o["ename"]), joined(&o["evalue"])),
            _ => {
                let data = &o["data"];
                let plain = joined(&data["text/plain"]);
                let others: Vec<&str> = data.as_object().into_iter().flat_map(|d| d.keys()).map(String::as_str).filter(|k| *k != "text/plain").collect();
                if others.is_empty() { plain } else { format!("{plain} [also as {}]", others.join(", ")) }
            }
        };
        out.push_str(short(&text).trim_end());
        out.push('\n');
    }
    out
}

/// Cells `which` (all without it) as text.
pub fn show_cells(nb: &Value, which: Option<&[usize]>) -> String {
    let mut out = String::new();
    for (i, cell) in nb["cells"].as_array().into_iter().flatten().enumerate() {
        if which.is_some_and(|w| !w.contains(&i)) {
            continue;
        }
        let _ = writeln!(out, "--- cell {i} ({}) ---\n{}", cell["cell_type"].as_str().unwrap_or("?"), joined(&cell["source"]).trim_end());
        let shown = outputs(cell);
        if !shown.trim().is_empty() {
            let _ = writeln!(out, "--- output of cell {i} ---\n{}", shown.trim_end());
        }
    }
    out
}

pub fn load(at: &At, bytes: Vec<u8>) -> R<Value> {
    if at.kind() != "notebook" {
        return Err("This is not a notebook (.ipynb).".into());
    }
    notebook::load_str(&fsutil::utf8(bytes)?)
}

pub fn read_notebook(ctx: &Ctx, v: Value) -> R<Reply> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct A {
        library: Option<Value>,
        path: String,
    }
    let a: A = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Read)?;
    let bytes = at.loc.read(&at.rel)?;
    let version = fsutil::version(&bytes);
    let nb = load(&at, bytes)?;
    let mut facts = json!({
        "library": at.root,
        "path": at.rel,
        "version": version,
        "cells": nb["cells"].as_array().map_or(0, Vec::len),
        "language": nb["metadata"]["kernelspec"]["language"].as_str().or(nb["metadata"]["language_info"]["name"].as_str()),
    });
    let (text, cut) = part_of(&show_cells(&nb, None), 1, usize::MAX);
    if cut.is_some() {
        facts["note"] = "The notebook is too long to show whole. read_file with an offset shows the rest as raw JSON.".into();
    }
    Ok(Reply::text(&facts, text))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CellChange {
    action: String,
    index: usize,
    source: Option<String>,
    cell_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditNotebook {
    library: Option<Value>,
    path: String,
    version: String,
    changes: Vec<CellChange>,
}

fn new_cell(kind: &str, id: Value, source: &str) -> R<Value> {
    let mut cell = json!({ "cell_type": kind, "id": id, "metadata": {}, "source": source });
    match kind {
        "code" => {
            cell["outputs"] = json!([]);
            cell["execution_count"] = Value::Null;
        }
        "markdown" | "raw" => {}
        _ => return Err(format!("There is no cell type \u{201c}{kind}\u{201d}: use code, markdown or raw.")),
    }
    Ok(cell)
}

fn change_cells(cells: &mut Vec<Value>, changes: &[CellChange]) -> R<()> {
    for (n, c) in changes.iter().enumerate() {
        let n = n + 1;
        let there = cells.len();
        let last = if c.action == "insert" { there } else { there.saturating_sub(1) };
        if c.index > last || (there == 0 && c.action != "insert") {
            return Err(format!("Change {n}: there is no cell {} (the notebook has {there}). Nothing was changed.", c.index));
        }
        let source = || c.source.as_deref().ok_or(format!("Change {n}: source is missing."));
        match c.action.as_str() {
            "insert" => {
                let id = uuid::Uuid::new_v4().to_string()[..8].into();
                cells.insert(c.index, new_cell(c.cell_type.as_deref().unwrap_or("code"), id, source()?)?);
            }
            "replace" => {
                let cell = &mut cells[c.index];
                match c.cell_type.as_deref() {
                    Some(kind) if cell["cell_type"] != kind => *cell = new_cell(kind, cell["id"].clone(), source()?)?,
                    _ => {
                        let new = source()?;
                        // The output of other code would be taken for this code's.
                        if cell["cell_type"] == "code" && joined(&cell["source"]) != new {
                            cell["outputs"] = json!([]);
                            cell["execution_count"] = Value::Null;
                        }
                        cell["source"] = new.into();
                    }
                }
            }
            "delete" => {
                cells.remove(c.index);
            }
            other => return Err(format!("Change {n}: there is no action \u{201c}{other}\u{201d}: use insert, replace or delete.")),
        }
    }
    Ok(())
}

pub fn edit_notebook(ctx: &Ctx, v: Value) -> R<Reply> {
    let a: EditNotebook = args(v)?;
    let at = ctx.existing(&a.library, &a.path, Level::Write)?;
    let mut nb = load(&at, read_for_change(ctx, &at, &a.version)?)?;
    change_cells(nb["cells"].as_array_mut().ok_or("The notebook has no cells.")?, &a.changes)?;
    replace(ctx, &at, notebook::to_text(&nb)?.as_bytes(), &a.version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_have_excels_letters() {
        for (c, name) in [(0, "A"), (25, "Z"), (26, "AA"), (51, "AZ"), (52, "BA"), (701, "ZZ"), (702, "AAA"), (16_383, "XFD")] {
            assert_eq!(column(c), name);
        }
    }

    #[test]
    fn a_grid_keeps_gaps_and_one_line_per_row() {
        let cell = |r, c, value: &str| SheetCell { r, c, value: value.into(), ..Default::default() };
        let text = grid(&[cell(0, 0, "a"), cell(0, 2, "c\nd"), cell(2, 1, "b")], (0, 2), (0, 2));
        assert_eq!(text, ("row\tA\tB\tC\n1\ta\t\tc\\nd\n3\t\tb\n".to_string(), None));
        let long: Vec<SheetCell> = (0..9).map(|r| cell(r, 0, &"x".repeat(20_000))).collect();
        assert_eq!(grid(&long, (0, 8), (0, 0)).1, Some(2));
    }

    #[test]
    fn pictures_stay_in_the_library() {
        assert_eq!(picture_path("a/b", "../img/x%20y.png").as_deref(), Some("a/img/x y.png"));
        assert_eq!(picture_path("a", "/img/x.png").as_deref(), Some("img/x.png"));
        for bad in ["../../x.png", "https://example.com/x.png", "C:/x.png", "file:///x.png", "data:image/png;base64,AA"] {
            assert_eq!(picture_path("a", bad), None, "{bad}");
        }
    }
}
