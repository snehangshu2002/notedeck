//! Pure-Rust spreadsheet reading (calamine + RFC 4180 CSV/TSV)
//! and patch-editing writes (umya-spreadsheet for .xlsx/.xlsm, RFC 4180 for .csv/.tsv).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fsutil;

use calamine::{open_workbook_auto, Data, ExcelDateTime, Reader};
pub use notedeck_types::{BookInfo, SheetCell, SheetEdit, SheetInfo};

/// Excel's own limits: nothing beyond them is read.
pub const MAX_ROWS: usize = 1_048_576;
pub const MAX_COLS: usize = 16_384;
/// Non-empty cells kept in memory per workbook; past this the book is marked truncated.
pub const MAX_CELLS: usize = 1_000_000;
/// Largest window one `read_sheet_window` call returns.
pub const MAX_WINDOW_ROWS: usize = 1000;
pub const MAX_WINDOW_COLS: usize = 500;
/// Most hits one `search_sheet` call returns.
pub const MAX_SEARCH_HITS: usize = 50_000;

/// The text the grid shows: the value, or `=formula` when there is no cached value.
fn shown(cell: &SheetCell) -> std::borrow::Cow<'_, str> {
    match &cell.formula {
        Some(f) if cell.value.is_empty() => format!("={f}").into(),
        _ => cell.value.as_str().into(),
    }
}

/// One parsed sheet: non-empty cells by row, each row sorted by column.
#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub name: String,
    pub rows: usize,
    pub cols: usize,
    pub cells: BTreeMap<usize, Vec<SheetCell>>,
}

impl Sheet {
    fn from_cells(name: String, rows: usize, cols: usize, cells: impl IntoIterator<Item = SheetCell>) -> Self {
        let mut by_row: BTreeMap<usize, Vec<SheetCell>> = BTreeMap::new();
        for cell in cells {
            by_row.entry(cell.r).or_default().push(cell);
        }
        for row in by_row.values_mut() {
            row.sort_by_key(|c| c.c);
        }
        Sheet { name, rows, cols, cells: by_row }
    }

    /// Non-empty cells in `rows × cols`, row-major.
    pub fn window(&self, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) -> Vec<SheetCell> {
        let mut out = Vec::new();
        for row in self.cells.range(rows).map(|(_, v)| v) {
            let start = row.partition_point(|c| c.c < cols.start);
            out.extend(row[start..].iter().take_while(|c| c.c < cols.end).cloned());
        }
        out
    }

    /// `(row, col)` of cells whose shown text contains `query` (case-insensitive), row-major.
    pub fn search(&self, query: &str, limit: usize) -> Vec<[usize; 2]> {
        let q = query.to_lowercase();
        if q.is_empty() {
            return vec![];
        }
        self.cells
            .values()
            .flatten()
            .filter(|c| shown(c).to_lowercase().contains(&q))
            .map(|c| [c.r, c.c])
            .take(limit)
            .collect()
    }
}

/// A whole parsed workbook, kept in `SheetCache` while it is being viewed.
#[derive(Clone, Debug)]
pub struct Book {
    pub writable: bool,
    pub format: String,
    pub truncated: bool,
    pub sheets: Vec<Sheet>,
}

impl Book {
    pub fn info(&self) -> BookInfo {
        BookInfo {
            writable: self.writable,
            format: self.format.clone(),
            truncated: self.truncated,
            sheets: self
                .sheets
                .iter()
                .map(|s| SheetInfo { name: s.name.clone(), total_rows: s.rows, total_cols: s.cols })
                .collect(),
            version: String::new(), // filled in by the command
        }
    }

    fn cell_count(&self) -> usize {
        self.sheets.iter().flat_map(|s| s.cells.values()).map(Vec::len).sum()
    }

    pub fn sheet(&self, index: usize) -> Result<&Sheet, String> {
        self.sheets.get(index).ok_or_else(|| format!("No sheet number {}", index + 1))
    }
}

/// Parsed workbooks, so scrolling and find don't re-read the file. A cached book is used only
/// while the file's mtime and size are unchanged; `invalidate` drops it after a save.
#[derive(Default)]
pub struct SheetCache {
    books: Mutex<Vec<(PathBuf, (i64, i64), Arc<Book>)>>,
}

const CACHED_BOOKS: usize = 2;
/// A workbook with more cells than this is kept alone.
const BIG_BOOK_CELLS: usize = 100_000;

impl SheetCache {
    pub fn get(&self, path: &Path) -> Result<Arc<Book>, String> {
        let stamp = crate::library::stamp(path).ok_or("Cannot read file")?;
        {
            let mut books = self.books.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = books.iter().position(|(p, s, _)| p == path && *s == stamp) {
                let entry = books.remove(i);
                let book = entry.2.clone();
                books.insert(0, entry);
                return Ok(book);
            }
        }
        // Parse outside the lock: big workbooks take a while.
        let book = Arc::new(load_book(path)?);
        let mut books = self.books.lock().unwrap_or_else(|e| e.into_inner());
        books.retain(|(p, _, _)| p != path);
        books.insert(0, (path.to_path_buf(), stamp, book.clone()));
        let keep = if book.cell_count() > BIG_BOOK_CELLS { 1 } else { CACHED_BOOKS };
        books.truncate(keep);
        Ok(book)
    }

    /// Forget every book.
    pub fn clear(&self) {
        self.books.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn invalidate(&self, path: &Path) {
        self.books.lock().unwrap_or_else(|e| e.into_inner()).retain(|(p, _, _)| p != path);
    }
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn load_book(path: &Path) -> Result<Book, String> {
    let ext = ext_of(path);
    match ext.as_str() {
        "csv" => read_delimited(path, ',', "csv"),
        "tsv" => read_delimited(path, '\t', "tsv"),
        "xlsx" | "xlsm" => read_workbook(path, &ext, true),
        "xls" | "ods" | "xlsb" => read_workbook(path, &ext, false),
        _ => Err(format!("Unsupported spreadsheet format: .{ext}")),
    }
}

/// The file `bytes` (named `path`) with `edits` applied. Fails rather than guess when the bytes
/// can't be read, so a save never replaces a file with only the edited cells.
pub fn apply_edits(path: &Path, bytes: &[u8], edits: &[SheetEdit]) -> Result<Vec<u8>, String> {
    let ext = ext_of(path);
    match ext.as_str() {
        "csv" => edit_delimited(bytes, ',', edits),
        "tsv" => edit_delimited(bytes, '\t', edits),
        "xlsx" | "xlsm" => edit_xlsx(bytes, edits),
        "xls" | "ods" | "xlsb" => Err(format!(
            "In-place saving is not supported for .{ext} files. Save as .xlsx to preserve formatting and edit in NoteDeck."
        )),
        _ => Err(format!("Unsupported spreadsheet format: .{ext}")),
    }
}

// ------------------------------------------------------------------ calamine reader

fn format_excel_datetime(dt: &ExcelDateTime) -> String {
    if dt.is_duration() {
        let total_secs = (dt.as_f64() * 86_400.0).round() as i64;
        let sign = if total_secs < 0 { "-" } else { "" };
        let abs = total_secs.unsigned_abs();
        let h = abs / 3600;
        let m = (abs % 3600) / 60;
        let s = abs % 60;
        return format!("{sign}{h:02}:{m:02}:{s:02}");
    }
    let (y, m, d, hh, mm, ss, _ms) = dt.to_ymd_hms_milli();
    if hh == 0 && mm == 0 && ss == 0 {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    }
}

fn format_data(cell: &Data) -> (String, &'static str) {
    match cell {
        Data::Empty => (String::new(), "empty"),
        Data::String(s) => (s.clone(), "string"),
        Data::Int(n) => (n.to_string(), "number"),
        Data::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
                (format!("{}", *f as i64), "number")
            } else {
                (f.to_string(), "number")
            }
        }
        Data::Bool(b) => (if *b { "TRUE" } else { "FALSE" }.to_string(), "bool"),
        Data::DateTime(dt) => (format_excel_datetime(dt), "date"),
        Data::DateTimeIso(s) | Data::DurationIso(s) => (s.clone(), "date"),
        Data::Error(e) => (format!("{e:?}"), "error"),
    }
}

fn read_workbook(path: &Path, format: &str, writable: bool) -> Result<Book, String> {
    let mut wb = open_workbook_auto(path).map_err(|e| format!("Cannot open spreadsheet: {e}"))?;
    let names = wb.sheet_names();
    let mut sheets = Vec::with_capacity(names.len());
    let mut truncated = false;
    let mut budget = MAX_CELLS;

    for name in names {
        let range = wb.worksheet_range(&name).ok();
        let formulas = wb.worksheet_formula(&name).ok();

        let (end_r, end_c) = {
            let mut er = 0usize;
            let mut ec = 0usize;
            if let Some(ref rg) = range {
                if let Some((re, ce)) = rg.end() {
                    er = er.max(re as usize + 1);
                    ec = ec.max(ce as usize + 1);
                }
            }
            if let Some(ref fg) = formulas {
                if let Some((re, ce)) = fg.end() {
                    er = er.max(re as usize + 1);
                    ec = ec.max(ce as usize + 1);
                }
            }
            (er, ec)
        };

        if end_r > MAX_ROWS || end_c > MAX_COLS {
            truncated = true;
        }
        let max_r = end_r.min(MAX_ROWS);
        let max_c = end_c.min(MAX_COLS);

        let mut map: BTreeMap<(usize, usize), SheetCell> = BTreeMap::new();

        if let Some(rg) = range {
            let (base_r, base_c) = rg
                .start()
                .map(|(r, c)| (r as usize, c as usize))
                .unwrap_or((0, 0));
            for (dr, dc, d) in rg.used_cells() {
                let r = base_r + dr;
                let c = base_c + dc;
                if r >= max_r || c >= max_c {
                    continue;
                }
                let (value, kind) = format_data(d);
                if kind == "empty" {
                    continue;
                }
                if map.len() >= budget {
                    truncated = true;
                    break;
                }
                map.insert(
                    (r, c),
                    SheetCell {
                        r,
                        c,
                        value,
                        formula: None,
                        kind: kind.to_string(),
                    },
                );
            }
        }

        if let Some(fg) = formulas {
            let (base_r, base_c) = fg
                .start()
                .map(|(r, c)| (r as usize, c as usize))
                .unwrap_or((0, 0));
            for (dr, dc, f) in fg.used_cells() {
                let r = base_r + dr;
                let c = base_c + dc;
                if r >= max_r || c >= max_c || f.is_empty() {
                    continue;
                }
                if map.len() >= budget && !map.contains_key(&(r, c)) {
                    truncated = true;
                    continue;
                }
                let entry = map.entry((r, c)).or_insert(SheetCell {
                    r,
                    c,
                    value: String::new(),
                    formula: None,
                    kind: "empty".to_string(),
                });
                entry.formula = Some(f.clone());
            }
        }

        budget -= map.len();
        sheets.push(Sheet::from_cells(name, max_r, max_c, map.into_values()));
    }

    Ok(Book {
        writable,
        format: format.to_string(),
        truncated,
        sheets,
    })
}

// ------------------------------------------------------------------ umya-spreadsheet writer

fn edit_xlsx(bytes: &[u8], edits: &[SheetEdit]) -> Result<Vec<u8>, String> {
    let mut wb = umya_spreadsheet::reader::xlsx::read_reader(std::io::Cursor::new(bytes), true)
        .map_err(|e| format!("Cannot read spreadsheet for saving: {e}"))?;

    for edit in edits {
        let sheet = wb
            .sheet_by_name_mut(&edit.sheet)
            .map_err(|_| format!("Sheet not found: {}", edit.sheet))?;
        let col = (edit.c + 1) as u32;
        let row = (edit.r + 1) as u32;
        let cell = sheet.cell_mut((col, row));
        let val = edit.value.as_str();
        if val.is_empty() {
            cell.set_value("");
        } else if let Some(formula) = val.strip_prefix('=') {
            cell.set_formula(formula);
        } else if val.eq_ignore_ascii_case("true") {
            cell.set_value_bool(true);
        } else if val.eq_ignore_ascii_case("false") {
            cell.set_value_bool(false);
        } else if let Some(num) = parse_strict_number(val) {
            cell.set_value_number(num);
        } else {
            cell.set_value_string(val);
        }
    }

    let mut out = Vec::new();
    umya_spreadsheet::writer::xlsx::write_writer(&wb, &mut out)
        .map_err(|e| format!("Cannot save spreadsheet: {e}"))?;
    Ok(out)
}

fn parse_strict_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    // Preserve leading-zero identifiers like "00123" or "07" as strings.
    let unsigned = t.strip_prefix('-').or_else(|| t.strip_prefix('+')).unwrap_or(t);
    if unsigned.len() > 1 && unsigned.starts_with('0') && unsigned.as_bytes()[1].is_ascii_digit() {
        return None;
    }
    let n = t.parse::<f64>().ok()?;
    if n.is_finite() { Some(n) } else { None }
}

// ------------------------------------------------------------------ RFC 4180 CSV / TSV

fn parse_delimited(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delim {
            row.push(std::mem::take(&mut field));
        } else if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else if ch == '\n' {
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(ch);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn format_delimited(rows: &[Vec<String>], delim: char) -> String {
    let mut out = String::new();
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            out.push('\n');
        }
        for (ci, field) in row.iter().enumerate() {
            if ci > 0 {
                out.push(delim);
            }
            let needs_quote = field.contains(delim)
                || field.contains('"')
                || field.contains('\n')
                || field.contains('\r');
            if needs_quote {
                out.push('"');
                for c in field.chars() {
                    if c == '"' {
                        out.push('"');
                    }
                    out.push(c);
                }
                out.push('"');
            } else {
                out.push_str(field);
            }
        }
    }
    if !rows.is_empty() {
        out.push('\n');
    }
    out
}

fn read_delimited(path: &Path, delim: char, format: &str) -> Result<Book, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("Cannot read file: {e}"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let parsed = parse_delimited(text, delim);
    let mut truncated = false;
    let total_rows = parsed.len();
    let total_cols = parsed.iter().map(|r| r.len()).max().unwrap_or(0);
    if total_rows > MAX_ROWS || total_cols > MAX_COLS {
        truncated = true;
    }
    let rows = total_rows.min(MAX_ROWS);
    let cols = total_cols.min(MAX_COLS);
    let mut cells = Vec::new();
    'rows: for (r, row) in parsed.into_iter().take(MAX_ROWS).enumerate() {
        for (c, val) in row.into_iter().take(MAX_COLS).enumerate() {
            if val.is_empty() {
                continue;
            }
            if cells.len() >= MAX_CELLS {
                truncated = true;
                break 'rows;
            }
            let kind = if parse_strict_number(&val).is_some() {
                "number"
            } else if val.eq_ignore_ascii_case("true") || val.eq_ignore_ascii_case("false") {
                "bool"
            } else {
                "string"
            };
            cells.push(SheetCell {
                r,
                c,
                value: val,
                formula: None,
                kind: kind.to_string(),
            });
        }
    }
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Sheet1".to_string());
    Ok(Book {
        writable: true,
        format: format.to_string(),
        truncated,
        sheets: vec![Sheet::from_cells(name, rows, cols, cells)],
    })
}

fn edit_delimited(bytes: &[u8], delim: char, edits: &[SheetEdit]) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "Cannot save: the file isn't UTF-8 text".to_string())?;
    let (bom, existing) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest), // Excel needs the mark to read accents
        None => ("", text),
    };
    let mut rows = parse_delimited(existing, delim);
    for edit in edits {
        if rows.len() <= edit.r {
            rows.resize_with(edit.r + 1, Vec::new);
        }
        let row = &mut rows[edit.r];
        if row.len() <= edit.c {
            row.resize(edit.c + 1, String::new());
        }
        row[edit.c] = edit.value.clone();
    }
    // Trim trailing completely empty rows created during editing.
    while rows
        .last()
        .map(|r| r.iter().all(|c| c.is_empty()))
        .unwrap_or(false)
    {
        rows.pop();
    }
    Ok(format!("{bom}{}", format_delimited(&rows, delim)).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sheet(path: &Path, edits: &[SheetEdit]) -> Result<(), String> {
        fsutil::atomic_write(path, &apply_edits(path, &fs::read(path).unwrap(), edits)?)
    }

    #[test]
    fn a_csv_that_cannot_be_decoded_is_not_replaced_by_the_edits() {
        let edits = [SheetEdit { sheet: String::new(), r: 0, c: 1, value: "new".into() }];
        assert!(apply_edits(Path::new("a.csv"), b"caf\xe9,1\nx,2\n", &edits).is_err());
        let out = apply_edits(Path::new("a.csv"), "\u{feff}caf\u{e9},1\nx,2\n".as_bytes(), &edits).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\u{feff}caf\u{e9},new\nx,2\n");
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("notedeck_sheets_tests");
        let _ = fs::create_dir_all(&dir);
        dir.join(name)
    }

    #[test]
    fn csv_round_trip_with_quotes_and_edits() {
        let p = temp_path("roundtrip.csv");
        fs::write(&p, "Name,Note,Score\n\"Alice, B.\",\"He said \"\"hi\"\"\",42\n").unwrap();

        let book = load_book(&p).unwrap();
        assert!(book.writable);
        assert_eq!(book.format, "csv");
        let s = &book.sheets[0];
        assert_eq!(s.cells.values().flatten().find(|c| c.r == 1 && c.c == 0).unwrap().value, "Alice, B.");
        assert_eq!(s.cells.values().flatten().find(|c| c.r == 1 && c.c == 1).unwrap().value, "He said \"hi\"");
        assert_eq!(s.cells.values().flatten().find(|c| c.r == 1 && c.c == 2).unwrap().kind, "number");

        write_sheet(
            &p,
            &[
                SheetEdit { sheet: s.name.clone(), r: 1, c: 2, value: "99".into() },
                SheetEdit { sheet: s.name.clone(), r: 2, c: 0, value: "Bob".into() },
            ],
        )
        .unwrap();

        let updated = load_book(&p).unwrap();
        let us = &updated.sheets[0];
        assert_eq!(us.cells.values().flatten().find(|c| c.r == 1 && c.c == 2).unwrap().value, "99");
        assert_eq!(us.cells.values().flatten().find(|c| c.r == 2 && c.c == 0).unwrap().value, "Bob");
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn xlsx_round_trip_preserves_formulas_and_edits() {
        let p = temp_path("roundtrip.xlsx");
        let mut wb = umya_spreadsheet::new_file();
        let sheet = wb.sheet_mut(0).unwrap();
        sheet.set_name("Budget");
        sheet.cell_mut((1, 1)).set_value_string("Item");
        sheet.cell_mut((2, 1)).set_value_string("Cost");
        sheet.cell_mut((1, 2)).set_value_string("Coffee");
        sheet.cell_mut((2, 2)).set_value_number(5.5);
        sheet.cell_mut((1, 3)).set_value_string("Total");
        sheet.cell_mut((2, 3)).set_formula("SUM(B2:B2)");
        umya_spreadsheet::writer::xlsx::write(&wb, &p).unwrap();

        let book = load_book(&p).unwrap();
        assert!(book.writable);
        assert_eq!(book.sheets[0].name, "Budget");
        assert_eq!(
            book.sheets[0]
                .cells
                .values()
                .flatten()
                .find(|c| c.r == 2 && c.c == 1)
                .unwrap()
                .formula
                .as_deref(),
            Some("SUM(B2:B2)")
        );

        write_sheet(
            &p,
            &[SheetEdit {
                sheet: "Budget".into(),
                r: 1,
                c: 1,
                value: "12.25".into(),
            }],
        )
        .unwrap();

        let updated = load_book(&p).unwrap();
        let cells = &updated.sheets[0].cells;
        assert_eq!(cells.values().flatten().find(|c| c.r == 1 && c.c == 1).unwrap().value, "12.25");
        assert_eq!(
            cells.values().flatten().find(|c| c.r == 2 && c.c == 1).unwrap().formula.as_deref(),
            Some("SUM(B2:B2)")
        );
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn window_search_and_cache() {
        let p = temp_path("window.csv");
        let mut text = String::new();
        for r in 0..3000 {
            text.push_str(&format!("r{r},{}{}\n", if r % 1000 == 7 { "Needle " } else { "" }, r * 2));
        }
        fs::write(&p, &text).unwrap();
        let cache = SheetCache::default();
        let book = cache.get(&p).unwrap();
        let info = book.info();
        assert!(!info.truncated, "3000 rows are no longer cut at 2000");
        assert_eq!((info.sheets[0].total_rows, info.sheets[0].total_cols), (3000, 2));
        let sheet = book.sheet(0).unwrap();
        let w = sheet.window(2500..2502, 1..2);
        assert_eq!(w.iter().map(|c| (c.r, c.c, c.value.as_str())).collect::<Vec<_>>(), [(2500, 1, "5000"), (2501, 1, "5002")]);
        assert!(sheet.window(5000..6000, 0..2).is_empty());
        assert_eq!(sheet.search("needle", 100), [[7, 1], [1007, 1], [2007, 1]]);
        assert_eq!(sheet.search("NEEDLE", 2).len(), 2);
        assert!(book.sheet(1).is_err());
        // Same file, unchanged: the cached book is reused.
        assert!(Arc::ptr_eq(&book, &cache.get(&p).unwrap()));
        cache.invalidate(&p);
        assert!(!Arc::ptr_eq(&book, &cache.get(&p).unwrap()));
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn cache_keeps_two_books_but_a_big_one_alone() {
        let small: Vec<_> = (0..3).map(|i| temp_path(&format!("small{i}.csv"))).collect();
        for p in &small {
            fs::write(p, "a,b\n").unwrap();
        }
        let big = temp_path("big.csv");
        fs::write(&big, "1,2\n".repeat(BIG_BOOK_CELLS / 2 + 1)).unwrap();
        let cache = SheetCache::default();
        let len = |c: &SheetCache| c.books.lock().unwrap().len();
        for p in &small {
            cache.get(p).unwrap();
        }
        assert_eq!(len(&cache), CACHED_BOOKS);
        cache.get(&big).unwrap();
        assert_eq!(len(&cache), 1);
        cache.clear();
        assert_eq!(len(&cache), 0);
        for p in small.iter().chain([&big]) {
            let _ = fs::remove_file(p);
        }
    }

    #[test]
    fn search_matches_formula_text_when_no_cached_value() {
        let sheet = Sheet::from_cells(
            "S".into(),
            2,
            2,
            vec![
                SheetCell { r: 1, c: 1, value: String::new(), formula: Some("SUM(A1:A2)".into()), kind: "empty".into() },
                SheetCell { r: 0, c: 0, value: "total".into(), formula: Some("X()".into()), kind: "string".into() },
            ],
        );
        assert_eq!(sheet.search("=sum", 10), [[1, 1]]);
        assert!(sheet.search("x()", 10).is_empty(), "a cell with a value is matched on its value");
        assert_eq!(sheet.window(0..2, 0..2).iter().map(|c| (c.r, c.c)).collect::<Vec<_>>(), [(0, 0), (1, 1)]);
    }

    #[test]
    fn shown_prefers_cached_value_over_raw_formula() {
        let with_cache = SheetCell {
            r: 0,
            c: 0,
            value: "42".into(),
            formula: Some("SUM(B2:B4)".into()),
            kind: "number".into(),
        };
        assert_eq!(shown(&with_cache), "42");
        assert_eq!(with_cache.formula.as_deref(), Some("SUM(B2:B4)"));

        let no_cache = SheetCell {
            r: 0,
            c: 1,
            value: String::new(),
            formula: Some("SUM(B2:B4)".into()),
            kind: "empty".into(),
        };
        assert_eq!(shown(&no_cache), "=SUM(B2:B4)");
    }

    #[test]
    fn strict_number_preserves_leading_zeros() {
        assert_eq!(parse_strict_number("42.5"), Some(42.5));
        assert_eq!(parse_strict_number("0"), Some(0.0));
        assert_eq!(parse_strict_number("0.5"), Some(0.5));
        assert_eq!(parse_strict_number("00123"), None);
        assert_eq!(parse_strict_number("NaN"), None);
    }

    #[test]
    fn sheet_range_to_latex_and_refresh_tables() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("notedeck-latex-tbl-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let csv_path = dir.join("metrics.csv");
        fs::write(&csv_path, "Metric,Value,Note\nAlpha,12.5,50% & $x_1$\nBeta,3,a~b^c {k}#1\n").unwrap();

        let tex_table = sheet_range_to_latex(&csv_path, "", "A1:C3").unwrap();
        assert!(tex_table.contains(r"\begin{tabular}{lrl}"), "expected numeric col r: {tex_table}");
        assert!(tex_table.contains(r"\toprule"));
        assert!(tex_table.contains(r"\midrule"));
        assert!(tex_table.contains(r"\bottomrule"));
        assert!(tex_table.contains(r"50\% \& \$x\_1\$"));
        assert!(tex_table.contains(r"a\textasciitilde{}b\textasciicircum{}c \{k\}\#1"));

        let tex_path = dir.join("paper.tex");
        let tex_src = concat!(
            "Intro.\n",
            "% notedeck:table metrics.csv#A1:C3\n",
            "old stale table\n",
            "% notedeck:end\n",
            "Outro.\n",
        );
        fs::write(&tex_path, tex_src).unwrap();

        let refreshed = refresh_latex_tables(&dir, "paper.tex").unwrap();
        assert_eq!(refreshed.updated_count, 1);
        assert!(refreshed.content.contains("Intro.\n"));
        assert!(refreshed.content.contains("Outro.\n"));
        assert!(refreshed.content.contains(r"\toprule"));
        assert!(!refreshed.content.contains("old stale table"));

        // Running again with no changes reports 0 updates.
        let again = refresh_latex_tables(&dir, "paper.tex").unwrap();
        assert_eq!(again.updated_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}

// ------------------------------------------------------------------ Range extraction & LaTeX booktabs bridge

fn parse_cell_ref(s: &str) -> Result<(usize, usize), String> {
    let s = s.trim().replace('$', "");
    let split = s.find(|c: char| c.is_ascii_digit()).ok_or_else(|| format!("Invalid cell reference: {s}"))?;
    let col_str = &s[..split];
    let row_str = &s[split..];
    if col_str.is_empty() || !col_str.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(format!("Invalid column in cell reference: {s}"));
    }
    let mut col: usize = 0;
    for b in col_str.bytes() {
        col = col
            .checked_mul(26)
            .and_then(|v| v.checked_add((b.to_ascii_uppercase() - b'A' + 1) as usize))
            .ok_or("Column out of range")?;
    }
    let row: usize = row_str.parse().map_err(|_| format!("Invalid row in cell reference: {s}"))?;
    if row == 0 || col == 0 {
        return Err(format!("Cell reference must be 1-based: {s}"));
    }
    Ok((row - 1, col - 1))
}

/// Parse an A1-style range (`B2:D6`, `A1`, or optional `Sheet1!B2:D6`) into
/// `(optional_sheet_name, (r0, c0), (r1, c1))` with 0-based inclusive bounds.
pub fn parse_sheet_range_spec(spec: &str) -> Result<(Option<String>, (usize, usize), (usize, usize)), String> {
    let trimmed = spec.trim();
    let (sheet_opt, range_part) = match trimmed.rsplit_once('!') {
        Some((sh, r)) => {
            let clean = sh.trim().trim_matches('\'');
            ((!clean.is_empty()).then(|| clean.to_string()), r.trim())
        }
        None => (None, trimmed),
    };
    if range_part.is_empty() {
        return Ok((sheet_opt, (0, 0), (49, 25)));
    }
    let (a, b) = match range_part.split_once(':') {
        Some((x, y)) => (parse_cell_ref(x)?, parse_cell_ref(y)?),
        None => {
            let c = parse_cell_ref(range_part)?;
            (c, c)
        }
    };
    let r0 = a.0.min(b.0);
    let r1 = a.0.max(b.0);
    let c0 = a.1.min(b.1);
    let c1 = a.1.max(b.1);
    if (r1 - r0 + 1) > MAX_WINDOW_ROWS || (c1 - c0 + 1) > MAX_WINDOW_COLS {
        return Err("Selected range is too large".into());
    }
    Ok((sheet_opt, (r0, c0), (r1, c1)))
}

/// Read a rectangular range from a spreadsheet (XLSX/XLSM/XLS/ODS/CSV/TSV) as dense display strings.
pub fn read_range_matrix(
    path: &Path,
    sheet_hint: &str,
    range_spec: &str,
) -> Result<(String, Vec<Vec<String>>), String> {
    let (spec_sheet, (r0, c0), (r1, c1)) = parse_sheet_range_spec(range_spec)?;
    let book = load_book(path)?;
    let wanted = if !sheet_hint.trim().is_empty() {
        Some(sheet_hint.trim())
    } else {
        spec_sheet.as_deref()
    };
    let sheet = match wanted {
        Some(name) => book
            .sheets
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("Sheet “{name}” not found"))?,
        None => book.sheets.first().ok_or("Workbook has no sheets")?,
    };

    // Clamp overly generous default ranges to actual sheet bounds.
    let eff_r1 = if range_spec.trim().is_empty() {
        r1.min(sheet.rows.saturating_sub(1))
    } else {
        r1
    };
    let eff_c1 = if range_spec.trim().is_empty() {
        c1.min(sheet.cols.saturating_sub(1))
    } else {
        c1
    };
    if sheet.rows == 0 || sheet.cols == 0 || r0 > eff_r1 || c0 > eff_c1 {
        return Ok((sheet.name.clone(), Vec::new()));
    }

    let n_rows = eff_r1 - r0 + 1;
    let n_cols = eff_c1 - c0 + 1;
    let mut matrix = vec![vec![String::new(); n_cols]; n_rows];
    for cell in sheet.window(r0..eff_r1 + 1, c0..eff_c1 + 1) {
        matrix[cell.r - r0][cell.c - c0] = shown(&cell).into_owned();
    }
    Ok((sheet.name.clone(), matrix))
}

fn is_numeric_cell(s: &str) -> bool {
    let t = s.trim().replace(',', "");
    !t.is_empty() && t.parse::<f64>().is_ok()
}

/// Convert a spreadsheet range into a LaTeX `booktabs` `tabular` environment.
pub fn sheet_range_to_latex(path: &Path, sheet: &str, range: &str) -> Result<String, String> {
    let (_, matrix) = read_range_matrix(path, sheet, range)?;
    if matrix.is_empty() {
        return Err("Range is empty".into());
    }
    let cols = matrix[0].len();
    let mut align = String::with_capacity(cols);
    for c in 0..cols {
        let body_cells: Vec<&str> = matrix
            .iter()
            .skip(1)
            .map(|r| r[c].trim())
            .filter(|s| !s.is_empty())
            .collect();
        let numeric = !body_cells.is_empty() && body_cells.iter().all(|s| is_numeric_cell(s));
        align.push(if numeric { 'r' } else { 'l' });
    }

    let format_row = |row: &[String]| -> String {
        row.iter()
            .map(|cell| {
                let single_line = cell.replace(['\r', '\n'], " ");
                crate::library::escape_latex(&single_line)
            })
            .collect::<Vec<_>>()
            .join(" & ")
    };

    let mut out = String::new();
    out.push_str(&format!("\\begin{{tabular}}{{{align}}}\n"));
    out.push_str("\\toprule\n");
    out.push_str(&format!("{} \\\\\n", format_row(&matrix[0])));
    if matrix.len() > 1 {
        out.push_str("\\midrule\n");
        for row in &matrix[1..] {
            out.push_str(&format!("{} \\\\\n", format_row(row)));
        }
    }
    out.push_str("\\bottomrule\n");
    out.push_str("\\end{tabular}");
    Ok(out)
}

/// Regenerate all `% notedeck:table <path>#<Sheet>!<Range>` ... `% notedeck:end` blocks
/// inside a `.tex` file atomically.
pub fn refresh_latex_tables(
    root_path: &Path,
    tex_rel: &str,
) -> Result<notedeck_types::LatexTableRefreshResult, String> {
    let tex_abs = crate::state::safe_join(root_path, tex_rel)?;
    let bytes = fs::read(&tex_abs).map_err(|e| e.to_string())?;
    let version = fsutil::version(&bytes);
    let text = fsutil::utf8(bytes)?;
    let tex_dir = tex_rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");

    let mut out = String::with_capacity(text.len());
    let mut updated_count = 0usize;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut i = 0usize;

    while i < lines.len() {
        let chunk = lines[i];
        let (line, eol) = if let Some(s) = chunk.strip_suffix("\r\n") {
            (s, "\r\n")
        } else if let Some(s) = chunk.strip_suffix('\n') {
            (s, "\n")
        } else {
            (chunk, "")
        };
        let trimmed = line.trim();
        if let Some(spec) = trimmed.strip_prefix("% notedeck:table ") {
            let spec = spec.trim();
            // Locate matching `% notedeck:end`.
            let mut end_idx = None;
            for (j, next_chunk) in lines.iter().enumerate().skip(i + 1) {
                if next_chunk.trim() == "% notedeck:end" {
                    end_idx = Some(j);
                    break;
                }
            }
            if let Some(end_j) = end_idx {
                let (file_spec, frag_spec) = match spec.split_once('#') {
                    Some((f, r)) => (f.trim(), r.trim()),
                    None => (spec, ""),
                };
                // Resolve sheet path relative to the `.tex` folder first, then root-relative.
                let rel_candidate = if tex_dir.is_empty() {
                    file_spec.to_string()
                } else {
                    format!("{tex_dir}/{file_spec}")
                };
                let sheet_abs = crate::state::safe_join(root_path, &rel_candidate)
                    .ok()
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        crate::state::safe_join(root_path, file_spec)
                            .ok()
                            .filter(|p| p.is_file())
                    });

                let existing_body: String = lines[i + 1..end_j].concat();
                if let Some(abs) = sheet_abs {
                    let regenerated = sheet_range_to_latex(&abs, "", frag_spec)?;
                    let normalized = if eol == "\r\n" {
                        format!("{}\r\n", regenerated.replace('\n', "\r\n"))
                    } else {
                        format!("{regenerated}\n")
                    };
                    out.push_str(chunk);
                    out.push_str(&normalized);
                    out.push_str(lines[end_j]);
                    if normalized != existing_body {
                        updated_count += 1;
                    }
                    i = end_j + 1;
                    continue;
                }
            }
        }
        out.push_str(chunk);
        i += 1;
    }

    if updated_count > 0 {
        fsutil::save(&tex_abs, out.as_bytes(), Some(&version))?;
    }
    Ok(notedeck_types::LatexTableRefreshResult {
        updated_count,
        version: fsutil::version(out.as_bytes()),
        content: out,
    })
}
