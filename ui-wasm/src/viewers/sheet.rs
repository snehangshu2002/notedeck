//! Spreadsheet viewer/editor (port of `sheetView` in `ui/viewers.js`).
//!
//! Virtualized grid: only the visible rows and columns (plus an overscan margin) are in the DOM,
//! with spacer rows/columns standing in for the rest. Cells come from Rust in tiles
//! (`read_sheet_window`); Rust keeps the parsed workbook cached while the file is unchanged.
//!
//! Each window is built as one HTML string and set with `innerHTML` (one reactive node per cell
//! would defeat the point of the virtualization), so the component itself only renders the
//! static `.sheet-wrap` skeleton and then drives the DOM imperatively through [`Sh`].
//!
//! The keyboard focus is on `.sheet-scroll` and the selected cell is only painted, so replacing the
//! cells never loses it. A cell is edited in one `<textarea>` laid over it (or in the formula bar);
//! what is being typed lives in `Sh::editing` until it is committed to `Sh::edits`.
//! Keys that need cells which are not loaded yet (Ctrl+arrow, F2, Delete ...) wait for them, and
//! what is pressed meanwhile waits in `Sh::queue`, so that no key ever reaches the wrong cell.
//! Every `RefCell` borrow in `Sh` is short and never held across a DOM call that can fire `blur`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::rc::{Rc, Weak};

use leptos::prelude::*;
use leptos::__reexports::send_wrapper::SendWrapper;
use leptos::task::spawn_local;
use notedeck_types::{DraftContent, BookInfo, SheetCell, SheetEdit};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Document, Element, Event, EventTarget, HtmlElement, HtmlTextAreaElement, KeyboardEvent, MouseEvent, ResizeObserver, Window};

use super::disk::{Disk, DiskApi};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, sheet_range_to_latex};
use crate::util::{esc, ext_of, js_call, sleep, storage_get, storage_set, toast};

const ROW_H: f64 = 26.0;
const COL_W: f64 = 112.0;
const MIN_HEAD_W: f64 = 56.0;
const TILE_R: usize = 100;
const TILE_C: usize = 50;
const MAX_TILES: usize = 300;
const OVERSCAN_R: usize = 20;
const OVERSCAN_C: usize = 4;
const MIN_COL_W: f64 = 36.0;
const MAX_COL_W: f64 = 1200.0;
/// Widest a column gets by fitting it to its content.
const MAX_FIT_W: f64 = 600.0;
/// Most cells one `read_sheet_window` call may span.
const READ_R: usize = 1000;
const READ_C: usize = 500;
const LAST_ROW: usize = 1_048_575;
const LAST_COL: usize = 16_383;
const MAX_COPY: usize = 5_000_000;
const MAX_PASTE: usize = 500_000;
/// Above this only the size of the selection is shown, not its sum.
const MAX_STATS: usize = 200_000;
const MAX_UNDO: usize = 100;
/// `localStorage`: `[["root:path#sheet", {"column": width}], ...]`, the last used at the end.
const WIDTHS_KEY: &str = "ndSheetCols";
const MAX_WIDTH_SHEETS: usize = 100;

const SKELETON: &str = r#"<div class="sub-toolbar"></div><div class="sheet-formula-bar"><span class="sheet-cell-ref">A1</span><span class="sheet-fx">fx</span><textarea class="sheet-formula-input" rows="1" wrap="off" spellcheck="false" autocomplete="off" aria-label="Cell content"></textarea></div><div class="sheet-scroll" tabindex="0" aria-label="Spreadsheet"><textarea class="sheet-editor" rows="1" wrap="off" tabindex="-1" spellcheck="false" autocomplete="off" aria-label="Edit cell"></textarea><table class="grid virtual"><colgroup></colgroup><thead></thead><tbody></tbody></table></div><div class="sheet-foot"><div class="sheet-tabs"></div><div class="sheet-stats"></div></div>"#;

fn cell_ref_label(r: usize, c: usize) -> String {
    format!("{}{}", col_label(c), r + 1)
}

fn norm_range(a: (usize, usize), b: (usize, usize)) -> (usize, usize, usize, usize) {
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
}

type Pos = (usize, usize);

fn in_range(sel: Option<(Pos, Pos)>, k: Pos) -> bool {
    sel.is_some_and(|(a, b)| {
        let (r0, c0, r1, c1) = norm_range(a, b);
        a != b && k.0 >= r0 && k.0 <= r1 && k.1 >= c0 && k.1 <= c1
    })
}

fn sel_cls(active: Option<Pos>, sel: Option<(Pos, Pos)>, k: Pos) -> &'static str {
    match (active == Some(k), in_range(sel, k)) {
        (true, true) => " active in-range",
        (true, false) => " active",
        (false, true) => " in-range",
        (false, false) => "",
    }
}

/// Line ends as a `<textarea>` gives them back.
fn norm_nl(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Tab-separated text as spreadsheets put it on the clipboard: a field with a tab, line break or
/// leading quote is quoted.
fn to_tsv(rows: impl Iterator<Item = Vec<String>>) -> String {
    let mut out = String::new();
    for (i, row) in rows.enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for (j, v) in row.iter().enumerate() {
            if j > 0 {
                out.push('\t');
            }
            if v.contains(['\t', '\n', '\r']) || v.starts_with('"') {
                let _ = write!(out, "\"{}\"", v.replace('"', "\"\""));
            } else {
                out.push_str(v);
            }
        }
    }
    out
}

fn from_tsv(text: &str) -> Vec<Vec<String>> {
    let text = norm_nl(text);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let mut rows = vec![vec![]];
    let mut rest = text;
    loop {
        // A quoted field, if its closing quote ends the field; else the text as it is.
        let mut field = None;
        if let Some(q) = rest.strip_prefix('"') {
            let mut from = 0;
            while let Some(i) = q[from..].find('"').map(|i| i + from) {
                if q[i + 1..].starts_with('"') {
                    from = i + 2;
                    continue;
                }
                let after = &q[i + 1..];
                if after.is_empty() || after.starts_with(['\t', '\n']) {
                    field = Some((q[..i].replace("\"\"", "\""), after));
                }
                break;
            }
        }
        let (value, after) = field.unwrap_or_else(|| {
            let end = rest.find(['\t', '\n']).unwrap_or(rest.len());
            (rest[..end].to_string(), &rest[end..])
        });
        rows.last_mut().unwrap().push(value);
        match after.chars().next() {
            Some('\t') => {}
            Some(_) => rows.push(vec![]),
            None => return rows,
        }
        rest = &after[1..];
    }
}

/// Saved column widths, the last used sheet at the end.
fn stored_widths() -> Vec<(String, BTreeMap<usize, f64>)> {
    storage_get(WIDTHS_KEY).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

fn col_label(c: usize) -> String {
    let mut s = String::new();
    let mut n = c as i64;
    while n >= 0 {
        s.insert(0, (b'A' + (n % 26) as u8) as char);
        n = n / 26 - 1;
    }
    s
}

/// `!isNaN(Number(s))` exactly as JS evaluates it (hex, exponents, "Infinity", ...).
fn js_is_number(s: &str) -> bool {
    !js_sys::Number::from(JsValue::from_str(s)).value_of().is_nan()
}

// ------------------------------------------------------------------ wire types

/// JS truthiness of `cell.formula`.
fn cell_formula(cell: &SheetCell) -> Option<&str> {
    cell.formula.as_deref().filter(|f| !f.is_empty())
}

#[derive(Serialize)]
struct PathArgs<'a> {
    root: u32,
    path: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowArgs<'a> {
    root: u32,
    path: &'a str,
    sheet_index: usize,
    row_start: usize,
    row_count: usize,
    col_start: usize,
    col_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchArgs<'a> {
    root: u32,
    path: &'a str,
    sheet_index: usize,
    query: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WriteArgs<'a> {
    root: u32,
    path: &'a str,
    edits: &'a [SheetEdit],
    expected: &'a str,
    /// Leave the file alone and write it, with the edits, to this new path.
    copy_to: Option<&'a str>,
}

// ------------------------------------------------------------------ state

struct SheetMeta {
    name: String,
    rows: usize,
    cols: usize,
}

enum Tile {
    Loading,
    Loaded(HashMap<(usize, usize), SheetCell>),
}

/// `(sheet, tile row, tile col)` -> (LRU stamp, tile). The lowest stamp is evicted first.
#[derive(Default)]
struct Tiles {
    map: HashMap<(usize, usize, usize), (u64, Tile)>,
    clock: u64,
}

#[derive(Clone, Copy)]
struct Win {
    si: usize,
    r0: usize,
    r1: usize,
    c0: usize,
    c1: usize,
}

#[derive(Default)]
struct FindState {
    query: String,
    hits: Vec<(usize, usize)>,
    idx: Option<usize>,
    set: HashSet<(usize, usize)>,
    active: Option<(usize, usize)>,
}

/// The cell being edited, in the box over it or in the formula bar.
struct Editing {
    r: usize,
    c: usize,
    /// What the cell held at the start, and the same as the text box shows it.
    orig_raw: String,
    orig: String,
    in_bar: bool,
    /// Started by typing over the cell: arrow keys commit and move on.
    typed: bool,
    /// Something was typed. Until then closing the text box leaves the cell as it is.
    touched: bool,
    /// A save already wrote what was typed so far.
    flushed: bool,
}

/// One undoable change: (row, column, before, after).
struct Step {
    si: usize,
    cells: Vec<(usize, usize, String, String)>,
}

#[derive(Clone)]
struct Key {
    key: String,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

impl Key {
    fn printable(&self) -> bool {
        !self.ctrl && !self.alt && self.key.chars().count() == 1
    }
}

enum Input {
    Key(Key),
    Paste(String),
}

#[derive(Clone, Copy)]
enum Drag {
    Cells,
    Cols,
    Rows,
    Resize { c: usize, x: f64, w: f64 },
}

/// A cell read for copying, counting and so on.
struct Read {
    shown: String,
    raw: String,
    number: bool,
}

struct Disp {
    txt: String,
    raw_edit: String,
    cls: String,
    title: String,
}

struct Sh {
    root: u32,
    writable: bool,
    can_edit_cell: bool,
    /// Not all of the file is loaded: a cell that looks empty may hold something.
    truncated: bool,
    on_dirty: Rc<dyn Fn(bool)>,
    on_find_count: Rc<dyn Fn(FindCount)>,
    set_status: Rc<dyn Fn(String)>,
    doc: Document,
    window: Window,
    scroll: HtmlElement,
    table: HtmlElement,
    colgroup: HtmlElement,
    thead: HtmlElement,
    tbody: HtmlElement,
    tabs: HtmlElement,
    cell_ref_el: HtmlElement,
    formula_input: HtmlTextAreaElement,
    editor: HtmlTextAreaElement,
    stats: HtmlElement,
    latex_btn: Option<HtmlElement>,

    path: RefCell<String>,
    disk: Rc<Disk>,
    sheets: RefCell<Vec<SheetMeta>>,
    /// sheet index -> (row, col) -> raw edited value
    edits: RefCell<HashMap<usize, BTreeMap<(usize, usize), String>>>,
    /// Per sheet: rows and columns up to the last cell changed.
    edit_dims: RefCell<HashMap<usize, (usize, usize)>>,
    editing: RefCell<Option<Editing>>,
    /// A save is under way: the tiles may be older than the file.
    saving: Cell<bool>,
    undo: RefCell<Vec<Step>>,
    redo: RefCell<Vec<Step>>,
    /// Input waiting for a key that is still being worked on.
    queue: RefCell<Option<VecDeque<Input>>>,
    /// A key from `queue` is being handled.
    replaying: Cell<bool>,
    /// Column widths of the shown sheet that differ from `COL_W`.
    widths: RefCell<BTreeMap<usize, f64>>,
    drag: Cell<Option<Drag>>,
    /// Last pointer position while dragging.
    pointer: Cell<(f64, f64)>,
    /// The next frame renders even if the same cells stay in view.
    force: Cell<bool>,
    stats_seq: Cell<u64>,
    tiles: RefCell<Tiles>,
    destroyed: Cell<bool>,
    active: Cell<usize>,
    active_cell: Cell<Option<(usize, usize)>>,
    /// Where the selection started, and its other end.
    sel_range: Cell<Option<((usize, usize), (usize, usize))>>,
    /// The active cell and selection the page shows.
    painted: Cell<(Option<Pos>, Option<(Pos, Pos)>)>,
    extra_rows: Cell<usize>,
    row_h: Cell<f64>,
    win: Cell<Option<Win>>,
    td_index: RefCell<HashMap<(usize, usize), HtmlElement>>,

    find: RefCell<FindState>,
    find_seq: Cell<u64>,

    raf: Cell<Option<i32>>,
    raf_cb: RefCell<Option<Closure<dyn FnMut()>>>,
    observer: RefCell<Option<ResizeObserver>>,
    ro_cb: RefCell<Option<Closure<dyn FnMut()>>>,
    listeners: RefCell<Vec<(EventTarget, &'static str, Closure<dyn FnMut(Event)>)>>,
}

fn data(el: &Element, name: &str) -> Option<usize> {
    el.get_attribute(name)?.parse().ok()
}

impl Sh {
    fn dims(&self) -> (usize, usize) {
        let (rows, cols) = self.data_dims();
        if self.can_edit_cell {
            ((rows + 20 + self.extra_rows.get()).min(LAST_ROW + 1), cols.max(9))
        } else {
            (rows, cols)
        }
    }

    /// Rows and columns with data, unsaved cells included; at least one of each.
    fn data_dims(&self) -> (usize, usize) {
        let si = self.active.get();
        let (er, ec) = self.edit_dims.borrow().get(&si).copied().unwrap_or_default();
        let sheets = self.sheets.borrow();
        (sheets[si].rows.max(er).max(1), sheets[si].cols.max(ec).max(1))
    }

    // ---- columns

    /// Width of the row headers: room for the longest row number.
    fn head_w(&self) -> f64 {
        let digits = self.dims().0.to_string().len();
        MIN_HEAD_W.max(20.0 + 8.5 * digits as f64)
    }

    fn col_w(&self, c: usize) -> f64 {
        self.widths.borrow().get(&c).copied().unwrap_or(COL_W)
    }

    /// Left edge of a column, without the row headers.
    fn col_x(&self, c: usize) -> f64 {
        c as f64 * COL_W + self.widths.borrow().range(..c).map(|(_, w)| w - COL_W).sum::<f64>()
    }

    /// The column at `x`; the number of columns past the last one.
    fn col_at(&self, x: f64) -> usize {
        let (mut lo, mut hi) = (0, self.dims().1);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.col_x(mid + 1) <= x { lo = mid + 1 } else { hi = mid }
        }
        lo
    }

    fn widths_id(&self) -> String {
        format!("{}:{}#{}", self.root, self.path.borrow(), self.sheets.borrow()[self.active.get()].name)
    }

    fn load_widths(&self) {
        let id = self.widths_id();
        let found = stored_widths().into_iter().find(|(k, _)| *k == id).map(|(_, w)| w).unwrap_or_default();
        *self.widths.borrow_mut() = found.into_iter().map(|(c, w)| (c, w.clamp(MIN_COL_W, MAX_COL_W))).collect();
    }

    fn store_widths(&self) {
        let id = self.widths_id();
        let mut all = stored_widths();
        all.retain(|(k, _)| *k != id);
        all.push((id, self.widths.borrow().clone()));
        let extra = all.len().saturating_sub(MAX_WIDTH_SHEETS);
        all.drain(..extra);
        if let Ok(v) = serde_json::to_string(&all) {
            storage_set(WIDTHS_KEY, &v);
        }
    }

    /// Make a column as wide as its longest text.
    fn fit_column(self: &Rc<Self>, c: usize) {
        let this = self.clone();
        spawn_local(async move {
            let si = this.active.get();
            let Ok(cells) = this.read_range(si, 0, c, LAST_ROW, c).await else { return };
            if this.destroyed.get() || si != this.active.get() {
                return;
            }
            // The longest few by length: letters differ in width, so more than one is measured.
            let mut texts: Vec<(usize, String, bool)> = cells
                .into_values()
                .map(|v| (v.shown.chars().count(), v.shown.chars().take(300).collect(), v.raw.starts_with('=')))
                .collect();
            texts.sort_by(|a, b| b.0.cmp(&a.0));
            texts.truncate(60);
            let mut html = format!("<div>{}</div>", col_label(c));
            for (_, t, formula) in &texts {
                let _ = write!(html, r#"<div{}>{}</div>"#, if *formula { r#" class="formula""# } else { "" }, esc(t));
            }
            let Ok(probe) = this.doc.create_element("div") else { return };
            probe.set_class_name("sheet-measure");
            probe.set_inner_html(&html);
            let _ = this.scroll.append_child(&probe);
            let w = probe.get_bounding_client_rect().width();
            probe.remove();
            this.widths.borrow_mut().insert(c, (w + 20.0).ceil().clamp(MIN_COL_W, MAX_FIT_W));
            this.store_widths();
            this.render(true);
        });
    }

    // ---- tiles

    fn load_tile(self: &Rc<Self>, si: usize, tr: usize, tc: usize) {
        let k = (si, tr, tc);
        {
            let mut t = self.tiles.borrow_mut();
            t.clock += 1;
            let clk = t.clock;
            if let Some(e) = t.map.get_mut(&k) {
                e.0 = clk;
                return;
            }
            t.map.insert(k, (clk, Tile::Loading));
        }
        let this = self.clone();
        let path = self.path.borrow().clone();
        spawn_local(async move {
            let args = WindowArgs {
                root: this.root,
                path: &path,
                sheet_index: si,
                row_start: tr * TILE_R,
                row_count: TILE_R,
                col_start: tc * TILE_C,
                col_count: TILE_C,
            };
            let res = invoke::<_, Vec<SheetCell>>("read_sheet_window", &args).await;
            if this.destroyed.get() {
                return;
            }
            match res {
                Ok(cells) => {
                    {
                        let mut t = this.tiles.borrow_mut();
                        match t.map.get_mut(&k) {
                            Some(e) if matches!(e.1, Tile::Loading) => {
                                let m: HashMap<(usize, usize), SheetCell> =
                                    cells.into_iter().map(|c| ((c.r, c.c), c)).collect();
                                e.1 = Tile::Loaded(m);
                            }
                            _ => return,
                        }
                        while t.map.len() > MAX_TILES {
                            let oldest = t.map.iter().min_by_key(|(_, v)| v.0).map(|(k, _)| *k);
                            match oldest {
                                Some(o) => {
                                    t.map.remove(&o);
                                }
                                None => break,
                            }
                        }
                    }
                    if si == this.active.get() {
                        this.fill_tile(tr, tc);
                        this.refresh_orig(tr, tc);
                        this.update_formula_bar();
                    }
                }
                Err(err) => {
                    let mut t = this.tiles.borrow_mut();
                    if matches!(t.map.get(&k), Some((_, Tile::Loading))) {
                        t.map.remove(&k);
                    }
                    drop(t);
                    (this.set_status)(format!("Could not read cells: {err}"));
                }
            }
        });
    }

    /// Run `f` on the loaded cell at (si, r, c), if any.
    fn with_cell<T>(&self, si: usize, r: usize, c: usize, f: impl FnOnce(&SheetCell) -> T) -> Option<T> {
        let t = self.tiles.borrow();
        match t.map.get(&(si, r / TILE_R, c / TILE_C)) {
            Some((_, Tile::Loaded(m))) => m.get(&(r, c)).map(f),
            _ => None,
        }
    }

    fn is_loaded(&self, si: usize, r: usize, c: usize) -> bool {
        matches!(self.tiles.borrow().map.get(&(si, r / TILE_R, c / TILE_C)), Some((_, Tile::Loaded(_))))
            || self.edits.borrow().get(&si).is_some_and(|m| m.contains_key(&(r, c)))
    }

    /// The non-empty cells of a range, unsaved changes included, whether they are loaded or not.
    async fn read_range(&self, si: usize, r0: usize, c0: usize, r1: usize, c1: usize) -> Result<BTreeMap<Pos, Read>, String> {
        let (rows, cols) = {
            let s = &self.sheets.borrow()[si];
            (s.rows, s.cols)
        };
        let mut out = BTreeMap::new();
        // A save that ends while cells are read drops edits: look at them before and after.
        let edited = |out: &mut BTreeMap<Pos, Read>| {
            if let Some(m) = self.edits.borrow().get(&si) {
                for (&(r, c), v) in m.range((r0, 0)..=(r1, usize::MAX)).filter(|((_, c), _)| (c0..=c1).contains(c)) {
                    if v.is_empty() {
                        out.remove(&(r, c));
                    } else {
                        let number = !v.trim().is_empty() && js_is_number(v);
                        out.insert((r, c), Read { shown: v.clone(), raw: v.clone(), number });
                    }
                }
            }
        };
        let mut before = BTreeMap::new();
        edited(&mut before);
        let (re, ce) = ((r1 + 1).min(rows), (c1 + 1).min(cols));
        let mut add = |cell: &SheetCell| {
            let formula = cell_formula(cell).map(|f| format!("={}", f.trim_start_matches('=')));
            let shown = if cell.value.is_empty() { formula.clone().unwrap_or_default() } else { cell.value.clone() };
            if !shown.is_empty() {
                out.insert((cell.r, cell.c), Read { raw: formula.unwrap_or_else(|| shown.clone()), number: cell.kind == "number", shown });
            }
        };
        if r0 < re && c0 < ce {
            let tiles: Vec<_> = (r0 / TILE_R..=(re - 1) / TILE_R).flat_map(|tr| (c0 / TILE_C..=(ce - 1) / TILE_C).map(move |tc| (si, tr, tc))).collect();
            let loaded = {
                let t = self.tiles.borrow();
                tiles.len() <= MAX_TILES && tiles.iter().all(|k| matches!(t.map.get(k), Some((_, Tile::Loaded(_)))))
            };
            if loaded {
                let t = self.tiles.borrow();
                for k in &tiles {
                    if let Some((_, Tile::Loaded(m))) = t.map.get(k) {
                        m.values().filter(|x| (r0..re).contains(&x.r) && (c0..ce).contains(&x.c)).for_each(&mut add);
                    }
                }
            } else {
                let path = self.path.borrow().clone();
                for row_start in (r0..re).step_by(READ_R) {
                    for col_start in (c0..ce).step_by(READ_C) {
                        let args = WindowArgs {
                            root: self.root,
                            path: &path,
                            sheet_index: si,
                            row_start,
                            row_count: READ_R.min(re - row_start),
                            col_start,
                            col_count: READ_C.min(ce - col_start),
                        };
                        invoke::<_, Vec<SheetCell>>("read_sheet_window", &args).await?.iter().for_each(&mut add);
                    }
                }
            }
        }
        out.extend(before);
        edited(&mut out);
        Ok(out)
    }

    fn cell_display(&self, si: usize, r: usize, c: usize) -> Disp {
        if let Some(e) = self.edits.borrow().get(&si).and_then(|m| m.get(&(r, c))) {
            let is_formula = e.starts_with('=');
            let is_num = !is_formula && !e.trim().is_empty() && js_is_number(e);
            return Disp {
                txt: e.clone(),
                raw_edit: e.clone(),
                cls: format!("{}{}", if is_num { "num " } else { "" }, if is_formula { "formula" } else { "" }),
                title: if is_formula { e.clone() } else { String::new() },
            };
        }
        self.with_cell(si, r, c, |cell| {
            let mut txt = cell.value.clone();
            let formula = cell_formula(cell);
            if formula.is_some() && txt.is_empty() {
                txt = format!("={}", formula.unwrap_or(""));
            }
            let is_num = cell.kind == "number";
            let is_err = cell.kind == "error";
            let cls = format!(
                "{}{}{}",
                if is_num { "num " } else { "" },
                if is_err { "err " } else { "" },
                if formula.is_some() { "formula" } else { "" }
            );
            let title = match formula {
                Some(f) if f.starts_with('=') => f.to_string(),
                Some(f) => format!("={f}"),
                None => String::new(),
            };
            let raw_edit = if formula.is_some() { title.clone() } else { txt.clone() };
            Disp { txt, raw_edit, cls, title }
        })
        .unwrap_or(Disp { txt: String::new(), raw_edit: String::new(), cls: String::new(), title: String::new() })
    }

    fn hit_cls(&self, f: &FindState, k: (usize, usize)) -> &'static str {
        if f.set.contains(&k) {
            if f.active == Some(k) { " nd-cell-hit nd-cell-active" } else { " nd-cell-hit" }
        } else {
            ""
        }
    }

    fn has_multi_range(&self) -> bool {
        self.sel_range.get().is_some_and(|(a, b)| a != b)
    }

    fn update_formula_bar(&self) {
        let si = self.active.get();
        if let Some((r, c)) = self.active_cell.get() {
            let label = cell_ref_label(r, c);
            self.cell_ref_el.set_text_content(Some(&label));
            if self.editing.borrow().is_none() {
                self.formula_input.set_value(&self.cell_display(si, r, c).raw_edit);
            }
        } else {
            self.cell_ref_el.set_text_content(Some("—"));
            self.formula_input.set_value("");
        }
        if let Some(btn) = self.latex_btn.as_ref() {
            let multi = self.has_multi_range();
            let _ = btn.class_list().toggle_with_force("accent", multi);
            if let Some((a, b)) = self.sel_range.get().filter(|(a, b)| a != b) {
                let (r0, c0, r1, c1) = norm_range(a, b);
                let rng = format!("{}:{}", cell_ref_label(r0, c0), cell_ref_label(r1, c1));
                let _ = btn.set_attribute("title", &format!("Copy selected range {rng} as a LaTeX booktabs table"));
            } else {
                let _ = btn.set_attribute("title", "Copy active sheet range (up to 50 rows) as a LaTeX booktabs table");
            }
        }
    }

    /// Repaint the cells whose state differs from what is on the page, and the headers.
    fn repaint_selection(&self) {
        let now = (self.active_cell.get(), self.sel_range.get());
        let old = self.painted.replace(now);
        for (k, td) in self.td_index.borrow().iter() {
            if sel_cls(now.0, now.1, *k) != sel_cls(old.0, old.1, *k) {
                let cl = td.class_list();
                let _ = cl.toggle_with_force("active", now.0 == Some(*k));
                let _ = cl.toggle_with_force("in-range", in_range(now.1, *k));
            }
        }
        let Some((a, b)) = now.1 else { return };
        let (r0, c0, r1, c1) = norm_range(a, b);
        for (el, attr, from, to) in [(&self.thead, "data-c", c0, c1), (&self.tbody, "data-r", r0, r1)] {
            let Ok(list) = el.query_selector_all(&format!("th[{attr}]")) else { continue };
            for th in (0..list.length()).filter_map(|i| list.item(i)?.dyn_into::<Element>().ok()) {
                let on = data(&th, attr).is_some_and(|i| (from..=to).contains(&i));
                let _ = th.class_list().toggle_with_force("in-sel", on);
            }
        }
    }

    /// Select from `anchor`, which becomes the active cell, to `head`.
    fn set_sel(self: &Rc<Self>, active: Pos, anchor: Pos, head: Pos) {
        self.active_cell.set(Some(active));
        self.sel_range.set(Some((anchor, head)));
        self.repaint_selection();
        self.update_formula_bar();
        self.schedule_stats();
    }

    /// Move the active cell, or with `extend` the far end of the selection, and scroll to it.
    fn go(self: &Rc<Self>, r: usize, c: usize, extend: bool) {
        let (rows, cols) = self.dims();
        let (r, c) = (r.min(rows - 1), c.min(cols - 1));
        if self.can_edit_cell && r >= rows - 1 {
            self.extra_rows.set(self.extra_rows.get() + 20);
            self.render(true);
        }
        self.ensure_visible(r, c, false);
        self.render(false);
        match self.sel_range.get().filter(|_| extend) {
            Some((anchor, _)) => self.set_sel(self.active_cell.get().unwrap_or(anchor), anchor, (r, c)),
            None => self.set_sel((r, c), (r, c), (r, c)),
        }
    }

    fn step(self: &Rc<Self>, dr: isize, dc: isize, extend: bool) {
        let from = match self.sel_range.get() {
            Some((_, head)) if extend => Some(head),
            _ => self.active_cell.get(),
        };
        let (r, c) = from.unwrap_or_default();
        self.go(r.saturating_add_signed(dr), c.saturating_add_signed(dc), extend);
    }

    fn focus_grid(&self) {
        let fo = web_sys::FocusOptions::new();
        fo.set_prevent_scroll(true);
        let _ = self.scroll.focus_with_options(&fo);
    }

    /// Selected cells, cut off at the end of the data.
    fn selected(&self) -> Option<(usize, usize, usize, usize)> {
        let (a, b) = self.sel_range.get()?;
        let (r0, c0, r1, c1) = norm_range(a, b);
        let (rows, cols) = self.data_dims();
        (r0 < rows && c0 < cols).then(|| (r0, c0, r1.min(rows - 1), c1.min(cols - 1)))
    }

    /// Count, sum and average of the selection, shown a moment after it stops changing.
    fn schedule_stats(self: &Rc<Self>) {
        let seq = self.stats_seq.get() + 1;
        self.stats_seq.set(seq);
        let range = self.selected().filter(|_| self.has_multi_range());
        let Some((r0, c0, r1, c1)) = range else {
            self.stats.set_text_content(None);
            return;
        };
        let cells = (r1 - r0 + 1) * (c1 - c0 + 1);
        if cells > MAX_STATS {
            self.stats.set_text_content(Some(&format!("{} × {} cells", r1 - r0 + 1, c1 - c0 + 1)));
            return;
        }
        let this = self.clone();
        spawn_local(async move {
            sleep(120).await;
            if this.destroyed.get() || seq != this.stats_seq.get() {
                return;
            }
            let Ok(cells) = this.read_range(this.active.get(), r0, c0, r1, c1).await else { return };
            if this.destroyed.get() || seq != this.stats_seq.get() {
                return;
            }
            let nums: Vec<f64> = cells
                .values()
                .filter(|v| v.number)
                .map(|v| js_sys::Number::from(JsValue::from_str(&v.shown)).value_of())
                .filter(|n| n.is_finite())
                .collect();
            let mut text = format!("Count {}", cells.len());
            if !nums.is_empty() {
                // 12 digits: without the noise of adding binary fractions.
                let fmt = |n: f64| format!("{n:.11e}").parse::<f64>().unwrap_or(n).to_string();
                let sum: f64 = nums.iter().sum();
                let _ = write!(text, "   Sum {}   Average {}", fmt(sum), fmt(sum / nums.len() as f64));
            }
            this.stats.set_text_content(Some(&text));
        });
    }

    fn set_td(&self, td: &HtmlElement, r: usize, c: usize) {
        let d = self.cell_display(self.active.get(), r, c);
        td.set_text_content(Some(&d.txt));
        let hit = {
            let f = self.find.borrow();
            self.hit_cls(&f, (r, c))
        };
        let sel = sel_cls(self.active_cell.get(), self.sel_range.get(), (r, c));
        td.set_class_name(&format!("{}{}{}", d.cls, hit, sel));
        if d.title.is_empty() {
            let _ = td.remove_attribute("title");
        } else {
            let _ = td.set_attribute("title", &d.title);
        }
    }

    /// Fill freshly loaded cells into the rendered window.
    fn fill_tile(&self, tr: usize, tc: usize) {
        let Some(win) = self.win.get() else { return };
        if win.si != self.active.get() {
            return;
        }
        let ra = win.r0.max(tr * TILE_R);
        let rb = win.r1.min((tr + 1) * TILE_R);
        let ca = win.c0.max(tc * TILE_C);
        let cb = win.c1.min((tc + 1) * TILE_C);
        for r in ra..rb {
            for c in ca..cb {
                let td = self.td_index.borrow().get(&(r, c)).cloned();
                if let Some(td) = td {
                    self.set_td(&td, r, c);
                }
            }
        }
    }

    // ---- geometry

    fn visible_range(&self) -> (usize, usize, usize, usize) {
        let (rows, cols) = self.dims();
        let row_h = self.row_h.get();
        let head_h = match self.thead.offset_height() {
            0 => row_h,
            h => h as f64,
        };
        let top = self.scroll.scroll_top() as f64;
        let left = self.scroll.scroll_left() as f64;
        let ch = match self.scroll.client_height() {
            0 => 600.0,
            h => h as f64,
        };
        let cw = match self.scroll.client_width() {
            0 => 1000.0,
            w => w as f64,
        };
        let view_h = row_h.max(ch - head_h);
        let view_w = COL_W.max(cw - self.head_w());
        (
            rows.min((top / row_h).floor().max(0.0) as usize),
            rows.min(((top + view_h) / row_h).ceil().max(0.0) as usize),
            cols.min(self.col_at(left)),
            cols.min(self.col_at(left + view_w) + 1),
        )
    }

    fn ensure_visible(&self, r: usize, c: usize, center: bool) {
        let row_h = self.row_h.get();
        let head_h = match self.thead.offset_height() {
            0 => row_h,
            h => h as f64,
        };
        let view_h = self.scroll.client_height() as f64 - head_h;
        let view_w = self.scroll.client_width() as f64 - self.head_w();
        let y = r as f64 * row_h;
        let x = self.col_x(c);
        let col_w = self.col_w(c).min(view_w);
        let top = self.scroll.scroll_top() as f64;
        let left = self.scroll.scroll_left() as f64;
        if center {
            self.scroll.set_scroll_top((y - (view_h - row_h) / 2.0).max(0.0).round() as i32);
            self.scroll.set_scroll_left((x - (view_w - col_w) / 2.0).max(0.0).round() as i32);
            return;
        }
        if y < top {
            self.scroll.set_scroll_top(y.floor() as i32);
        } else if y + row_h > top + view_h {
            self.scroll.set_scroll_top((y + row_h - view_h).ceil() as i32);
        }
        if x < left {
            self.scroll.set_scroll_left(x.floor() as i32);
        } else if x + col_w > left + view_w {
            self.scroll.set_scroll_left((x + col_w - view_w).ceil() as i32);
        }
    }

    // ---- render

    fn render(self: &Rc<Self>, force: bool) {
        if self.destroyed.get() {
            return;
        }
        let active = self.active.get();
        let (rows, cols) = self.dims();
        let (vr0, vr1, vc0, vc1) = self.visible_range();
        if !force {
            if let Some(w) = self.win.get() {
                if w.si == active && vr0 >= w.r0 && vr1 <= w.r1 && vc0 >= w.c0 && vc1 <= w.c1 {
                    return;
                }
            }
        }
        self.painted.set((self.active_cell.get(), self.sel_range.get()));

        let row_h = self.row_h.get();
        let r0 = vr0.saturating_sub(OVERSCAN_R);
        let r1 = rows.min(vr1 + OVERSCAN_R);
        let c0 = vc0.saturating_sub(OVERSCAN_C);
        let c1 = cols.min(vc1 + OVERSCAN_C);
        self.win.set(Some(Win { si: active, r0, r1, c0, c1 }));

        let pad_l = self.col_x(c0);
        let pad_r = self.col_x(cols) - self.col_x(c1);
        let _ = self.table.style().set_property("width", &format!("{}px", self.head_w() + self.col_x(cols)));

        let mut s = String::with_capacity(256);
        let _ = write!(s, r#"<col style="width:{}px">"#, self.head_w());
        if c0 > 0 {
            let _ = write!(s, r#"<col style="width:{pad_l}px">"#);
        }
        for c in c0..c1 {
            let _ = write!(s, r#"<col style="width:{}px">"#, self.col_w(c));
        }
        if cols > c1 {
            let _ = write!(s, r#"<col style="width:{pad_r}px">"#);
        }
        self.colgroup.set_inner_html(&s);

        let mut head = String::with_capacity(64 + (c1 - c0) * 16);
        head.push_str(r#"<tr><th class="corner"></th>"#);
        if c0 > 0 {
            head.push_str(r#"<th class="pad"></th>"#);
        }
        for c in c0..c1 {
            let _ = write!(head, r#"<th data-c="{c}">{}<span class="col-grip before"></span><span class="col-grip" title="Drag to resize, double-click to fit"></span></th>"#, col_label(c));
        }
        if cols > c1 {
            head.push_str(r#"<th class="pad"></th>"#);
        }
        head.push_str("</tr>");
        self.thead.set_inner_html(&head);

        let span = 1 + usize::from(c0 > 0) + (c1 - c0) + usize::from(cols > c1);
        let mut body = String::with_capacity((r1 - r0) * (c1 - c0) * 48 + 256);
        if r0 > 0 {
            let _ = write!(body, r#"<tr class="pad" style="height:{}px"><td class="pad" colspan="{span}"></td></tr>"#, r0 as f64 * row_h);
        }
        {
            let f = self.find.borrow();
            for r in r0..r1 {
                let _ = write!(body, r#"<tr><th data-r="{r}">{}</th>"#, r + 1);
                if c0 > 0 {
                    body.push_str(r#"<td class="pad"></td>"#);
                }
                for c in c0..c1 {
                    let d = self.cell_display(active, r, c);
                    let _ = write!(body, r#"<td class="{}{}{}" data-r="{r}" data-c="{c}""#, d.cls, self.hit_cls(&f, (r, c)), sel_cls(self.active_cell.get(), self.sel_range.get(), (r, c)));
                    if !d.title.is_empty() {
                        let _ = write!(body, r#" title="{}""#, esc(&d.title));
                    }
                    body.push('>');
                    body.push_str(&esc(&d.txt));
                    body.push_str("</td>");
                }
                if cols > c1 {
                    body.push_str(r#"<td class="pad"></td>"#);
                }
                body.push_str("</tr>");
            }
        }
        if rows > r1 {
            let _ = write!(body, r#"<tr class="pad" style="height:{}px"><td class="pad" colspan="{span}"></td></tr>"#, (rows - r1) as f64 * row_h);
        }
        self.tbody.set_inner_html(&body);

        // tdIndex: walk the rows just created (spacer row first when r0 > 0).
        let mut idx: HashMap<(usize, usize), HtmlElement> = HashMap::with_capacity((r1 - r0) * (c1 - c0));
        let mut tr = self.tbody.first_element_child();
        if r0 > 0 {
            tr = tr.and_then(|t| t.next_element_sibling());
        }
        for r in r0..r1 {
            let Some(row) = tr else { break };
            let mut cell = row.first_element_child(); // the row header
            cell = cell.and_then(|t| t.next_element_sibling());
            if c0 > 0 {
                cell = cell.and_then(|t| t.next_element_sibling());
            }
            for c in c0..c1 {
                let Some(td) = cell else { break };
                cell = td.next_element_sibling();
                idx.insert((r, c), td.unchecked_into());
            }
            tr = row.next_element_sibling();
        }
        *self.td_index.borrow_mut() = idx;
        self.repaint_selection();
        self.place_editor();

        for tr in (r0 / TILE_R)..=(r0.max(r1.saturating_sub(1)) / TILE_R) {
            for tc in (c0 / TILE_C)..=(c0.max(c1.saturating_sub(1)) / TILE_C) {
                self.load_tile(active, tr, tc);
            }
        }
    }

    /// Rows are a fixed height; adopt the real one once if the engine lays them out differently.
    fn calibrate(self: &Rc<Self>) {
        let tr = self.tbody.query_selector("tr:not(.pad)").ok().flatten();
        let measured = tr.map(|t| t.get_bounding_client_rect().height()).unwrap_or(0.0);
        if measured > 0.0 && (measured - self.row_h.get()).abs() > 0.5 {
            self.row_h.set(measured);
            self.render(true);
        }
    }

    fn draw_tabs(&self) {
        let active = self.active.get();
        let mut s = String::new();
        for (i, sh) in self.sheets.borrow().iter().enumerate() {
            let _ = write!(s, r#"<button class="{}" data-i="{i}">{}</button>"#, if i == active { "active" } else { "" }, esc(&sh.name));
        }
        self.tabs.set_inner_html(&s);
    }

    fn select_sheet(self: &Rc<Self>, i: usize) {
        if i == self.active.get() {
            return;
        }
        self.end_edit(true);
        self.active.set(i);
        self.load_widths();
        self.active_cell.set(Some((0, 0)));
        self.sel_range.set(Some(((0, 0), (0, 0))));
        self.extra_rows.set(0);
        self.clear_cell_find();
        self.scroll.set_scroll_top(0);
        self.scroll.set_scroll_left(0);
        self.render(true);
        self.draw_tabs();
        self.update_formula_bar();
        self.schedule_stats();
        self.focus_grid();
    }

    fn on_scroll(self: &Rc<Self>) {
        if self.raf.get().is_some() || self.destroyed.get() {
            return;
        }
        if let Some(cb) = self.raf_cb.borrow().as_ref() {
            if let Ok(id) = self.window.request_animation_frame(cb.as_ref().unchecked_ref()) {
                self.raf.set(Some(id));
            }
        }
    }

    // ---- editing

    /// Put values into cells (unsaved), without a way back: see `change`.
    fn write_cells(self: &Rc<Self>, si: usize, cells: impl IntoIterator<Item = (usize, usize, String)>) {
        {
            let mut all = self.edits.borrow_mut();
            let edits = all.entry(si).or_default();
            let mut dims = self.edit_dims.borrow_mut();
            let dims = dims.entry(si).or_default();
            for (r, c, val) in cells {
                // Back to what the file has: nothing to save.
                let stored = self.with_cell(si, r, c, |cell| match cell_formula(cell) {
                    Some(f) => format!("={}", f.trim_start_matches('=')),
                    None => cell.value.clone(),
                });
                let loaded = matches!(self.tiles.borrow().map.get(&(si, r / TILE_R, c / TILE_C)), Some((_, Tile::Loaded(_))));
                let stored = stored.or(loaded.then(String::new));
                if !self.saving.get() && stored.as_deref() == Some(&val) {
                    edits.remove(&(r, c));
                    continue;
                }
                if !val.is_empty() {
                    *dims = (dims.0.max(r + 1), dims.1.max(c + 1));
                }
                edits.insert((r, c), val);
            }
            all.retain(|_, m| !m.is_empty());
        }
        (self.on_dirty)(!self.edits.borrow().is_empty() || self.saving.get());
        self.render(true);
        self.update_formula_bar();
        self.schedule_stats();
    }

    /// Change cells: (row, column, before, after). Can be undone.
    fn change(self: &Rc<Self>, si: usize, mut cells: Vec<(usize, usize, String, String)>) {
        cells.retain(|(_, _, before, after)| before != after);
        if cells.is_empty() {
            return;
        }
        if self.truncated && cells.iter().any(|(_, _, before, _)| before.is_empty()) {
            self.update_formula_bar();
            return self.refuse_empty();
        }
        self.write_cells(si, cells.iter().map(|(r, c, _, after)| (*r, *c, after.clone())));
        self.redo.borrow_mut().clear();
        let mut undo = self.undo.borrow_mut();
        undo.push(Step { si, cells });
        let extra = undo.len().saturating_sub(MAX_UNDO);
        undo.drain(..extra);
    }

    fn refuse_empty(&self) {
        toast("Only part of this file is loaded, so empty cells can't be changed: they may hold data", "error");
    }

    fn undo(self: &Rc<Self>, redo: bool) {
        let (from, to) = if redo { (&self.redo, &self.undo) } else { (&self.undo, &self.redo) };
        let Some(step) = from.borrow_mut().pop() else { return };
        self.select_sheet(step.si);
        self.write_cells(step.si, step.cells.iter().map(|(r, c, before, after)| (*r, *c, if redo { after } else { before }.clone())));
        let rows = || step.cells.iter().map(|x| x.0);
        let cols = || step.cells.iter().map(|x| x.1);
        let a = (rows().min().unwrap_or(0), cols().min().unwrap_or(0));
        let b = (rows().max().unwrap_or(0), cols().max().unwrap_or(0));
        self.go(a.0, a.1, false);
        self.set_sel(a, a, b);
        to.borrow_mut().push(step);
    }

    fn edit_box(&self, in_bar: bool) -> &HtmlTextAreaElement {
        if in_bar { &self.formula_input } else { &self.editor }
    }

    /// Edit the active cell: over the cell, starting with `initial` instead of what it holds, or
    /// in the formula bar (which has the focus already).
    fn start_edit(self: &Rc<Self>, initial: Option<&str>, in_bar: bool) {
        let Some((r, c)) = self.active_cell.get().filter(|_| self.can_edit_cell) else { return };
        let orig_raw = self.cell_display(self.active.get(), r, c).raw_edit;
        if self.truncated && orig_raw.is_empty() {
            if in_bar {
                self.focus_grid();
            }
            return self.refuse_empty();
        }
        let orig = norm_nl(&orig_raw);
        let text = initial.unwrap_or(&orig).to_string();
        let touched = initial.is_some_and(|t| !t.is_empty());
        *self.editing.borrow_mut() = Some(Editing { r, c, orig_raw, orig, in_bar, typed: initial.is_some(), touched, flushed: false });
        if in_bar {
            return;
        }
        self.ensure_visible(r, c, false);
        self.render(false);
        self.editor.set_value(&text);
        self.formula_input.set_value(&text);
        self.place_editor();
        let fo = web_sys::FocusOptions::new();
        fo.set_prevent_scroll(true);
        let _ = self.editor.focus_with_options(&fo);
        let end = text.encode_utf16().count() as u32;
        let _ = self.editor.set_selection_range(end, end);
        if touched {
            (self.on_dirty)(true);
        }
    }

    /// Lay the text box over the cell being edited, as wide as its text needs.
    fn place_editor(&self) {
        let at = self.editing.borrow().as_ref().filter(|e| !e.in_bar).map(|e| (e.r, e.c));
        let _ = self.editor.class_list().toggle_with_force("open", at.is_some());
        let Some((r, c)) = at else { return };
        let style = HtmlElement::style(&self.editor);
        let set = |k: &str, v: f64| {
            let _ = style.set_property(k, &format!("{v}px"));
        };
        let (row_h, col_w) = (self.row_h.get(), self.col_w(c));
        set("left", self.head_w() + self.col_x(c));
        set("top", self.thead.offset_height() as f64 + r as f64 * row_h);
        set("width", col_w);
        let lines = self.editor.value().matches('\n').count().min(9) as f64;
        set("height", row_h + lines * 18.0);
        let room = self.scroll.client_width() as f64 - self.head_w() - (self.col_x(c) - self.scroll.scroll_left() as f64).max(0.0) - 2.0;
        let need = self.editor.scroll_width() as f64;
        if need > self.editor.client_width() as f64 {
            set("width", (need + 12.0).min(room).max(col_w));
        }
    }

    fn on_draft(&self, in_bar: bool) {
        match self.editing.borrow_mut().as_mut() {
            Some(e) if e.in_bar == in_bar => e.touched = true,
            _ => return,
        }
        if !in_bar {
            self.formula_input.set_value(&self.editor.value());
            self.place_editor();
        }
        (self.on_dirty)(true);
    }

    /// The cells of a tile arrived: a cell that is being edited may only now have its old value.
    fn refresh_orig(&self, tr: usize, tc: usize) {
        let mut editing = self.editing.borrow_mut();
        let Some(e) = editing.as_mut().filter(|e| (e.r / TILE_R, e.c / TILE_C) == (tr, tc) && !e.flushed) else { return };
        let raw = self.cell_display(self.active.get(), e.r, e.c).raw_edit;
        let shown = norm_nl(&raw);
        if e.in_bar && self.formula_input.value() == e.orig {
            self.formula_input.set_value(&shown);
        }
        (e.orig_raw, e.orig) = (raw, shown);
    }

    /// Close the text box; `commit` keeps what was typed.
    fn end_edit(self: &Rc<Self>, commit: bool) {
        let Some(e) = self.editing.borrow_mut().take() else { return };
        self.place_editor();
        let si = self.active.get();
        let text = self.edit_box(e.in_bar).value();
        if commit && e.touched && text != e.orig {
            self.change(si, vec![(e.r, e.c, e.orig_raw, text)]);
        } else if e.flushed {
            self.write_cells(si, [(e.r, e.c, e.orig_raw)]);
        } else {
            (self.on_dirty)(!self.edits.borrow().is_empty() || self.saving.get());
            self.update_formula_bar();
        }
    }

    /// The cell and text being typed, if it is not among the edits yet.
    fn draft(&self) -> Option<(usize, usize, String)> {
        let editing = self.editing.borrow();
        let e = editing.as_ref()?;
        let text = self.edit_box(e.in_bar).value();
        let known = norm_nl(&self.cell_display(self.active.get(), e.r, e.c).raw_edit);
        (text != known && e.touched && (e.flushed || text != e.orig)).then_some((e.r, e.c, text))
    }

    fn draft_pending(&self) -> bool {
        self.draft().is_some()
    }

    /// Before a save: count what is being typed as an edit, and keep the text box open.
    fn flush_draft(self: &Rc<Self>) {
        let Some(cell) = self.draft() else { return };
        if let Some(e) = self.editing.borrow_mut().as_mut() {
            e.flushed = true;
        }
        self.write_cells(self.active.get(), [cell]);
    }

    // ---- keyboard

    /// Work that has to wait for cells. Keys and pastes until then are handled after it.
    fn defer(self: &Rc<Self>, work: impl std::future::Future<Output = ()> + 'static) {
        *self.queue.borrow_mut() = Some(VecDeque::new());
        let this = self.clone();
        spawn_local(async move {
            work.await;
            let mut waiting = this.queue.borrow_mut().take().unwrap_or_default();
            while !this.destroyed.get() {
                match waiting.pop_front() {
                    Some(Input::Key(k)) => {
                        this.replaying.set(true);
                        this.on_key(&k);
                        this.replaying.set(false);
                    }
                    Some(Input::Paste(t)) => this.paste(t),
                    None => break,
                }
                // That one has to wait too: the others go on waiting behind it.
                if let Some(q) = this.queue.borrow_mut().as_mut() {
                    q.append(&mut waiting);
                }
            }
        });
    }

    /// Queue input while something is being worked on. True when it was taken.
    fn wait_turn(&self, i: Input) -> bool {
        self.queue.borrow_mut().as_mut().map(|q| q.push_back(i)).is_some()
    }

    /// Handle a key press in the grid or the text box over a cell. True when it was used up.
    fn on_key(self: &Rc<Self>, k: &Key) -> bool {
        if self.editing.borrow().as_ref().is_some_and(|e| !e.in_bar) {
            let used = self.editor_key(k);
            // From the queue: the browser does not type it.
            if !used && self.replaying.get() {
                let mut text = self.editor.value();
                match k.key.as_str() {
                    "Backspace" => drop(text.pop()),
                    _ if k.printable() => text.push_str(&k.key),
                    _ => return false,
                }
                self.editor.set_value(&text);
                self.on_draft(false);
            }
            return used;
        }
        self.grid_key(k)
    }

    /// Keys shared by the text box and the formula bar.
    fn editor_key(self: &Rc<Self>, k: &Key) -> bool {
        let Some((typed, in_bar)) = self.editing.borrow().as_ref().map(|e| (e.typed, e.in_bar)) else { return false };
        let back = if k.shift { -1 } else { 1 };
        let (dr, dc) = match k.key.as_str() {
            "Enter" if k.alt || k.ctrl => {
                let el = self.edit_box(in_bar);
                let (a, b) = (el.selection_start().ok().flatten().unwrap_or(0), el.selection_end().ok().flatten().unwrap_or(0));
                let _ = el.set_range_text_with_start_and_end("\n", a, b);
                let _ = el.set_selection_range(a + 1, a + 1);
                self.on_draft(in_bar);
                return true;
            }
            "Enter" => (back, 0),
            "Tab" if !k.ctrl && !k.alt => (0, back),
            "ArrowUp" if typed && !k.ctrl && !k.shift && !k.alt => (-1, 0),
            "ArrowDown" if typed && !k.ctrl && !k.shift && !k.alt => (1, 0),
            "ArrowLeft" if typed && !k.ctrl && !k.shift && !k.alt => (0, -1),
            "ArrowRight" if typed && !k.ctrl && !k.shift && !k.alt => (0, 1),
            "Escape" => {
                self.end_edit(false);
                self.focus_grid();
                return true;
            }
            "F2" => return true, // not "rename the file"
            "s" | "S" if k.ctrl => {
                self.end_edit(true);
                self.focus_grid();
                return false; // and the shell saves
            }
            _ => return false,
        };
        self.end_edit(true);
        self.focus_grid();
        self.step(dr, dc, false);
        true
    }

    fn grid_key(self: &Rc<Self>, k: &Key) -> bool {
        if k.alt {
            return false;
        }
        let ce = self.can_edit_cell;
        let name = k.key.as_str();
        let arrow = match name {
            "ArrowUp" => Some((-1isize, 0isize)),
            "ArrowDown" => Some((1, 0)),
            "ArrowLeft" => Some((0, -1)),
            "ArrowRight" => Some((0, 1)),
            _ => None,
        };
        let (head_r, _) = match self.sel_range.get() {
            Some((_, h)) if k.shift => h,
            _ => self.active_cell.get().unwrap_or_default(),
        };
        let (rows, cols) = self.data_dims();
        if k.ctrl {
            match name.to_lowercase().as_str() {
                "home" => self.go(0, 0, k.shift),
                "end" => self.go(rows - 1, cols - 1, k.shift),
                "a" if !k.shift => self.select_all(),
                "c" if !k.shift => self.copy(false),
                "x" if !k.shift && ce => self.copy(true),
                "z" if ce => self.undo(k.shift),
                "y" if !k.shift && ce => self.undo(true),
                _ => match arrow {
                    Some((dr, dc)) => self.jump(dr, dc, k.shift),
                    None => return false,
                },
            }
            return true;
        }
        let page = ((self.scroll.client_height() as f64 / self.row_h.get()) as isize - 2).max(1);
        let back = if k.shift { -1 } else { 1 };
        match name {
            _ if arrow.is_some() => {
                let (dr, dc) = arrow.unwrap_or_default();
                self.step(dr, dc, k.shift);
            }
            "Home" => self.go(head_r, 0, k.shift),
            "End" => self.go(head_r, cols - 1, k.shift),
            "PageUp" => self.step(-page, 0, k.shift),
            "PageDown" => self.step(page, 0, k.shift),
            "Tab" => self.step(0, back, false),
            "Enter" if !ce || k.shift => self.step(back, 0, false),
            "Enter" | "F2" if ce => self.open_editor(None),
            "Delete" | "Backspace" if ce => self.clear_selected(),
            _ if ce && k.printable() => self.open_editor(Some(name.to_string())),
            _ => return false,
        }
        true
    }

    /// Edit the active cell, or replace it with `initial`, once its content is known.
    fn open_editor(self: &Rc<Self>, initial: Option<String>) {
        let Some((r, c)) = self.active_cell.get() else { return };
        let si = self.active.get();
        self.ensure_visible(r, c, false);
        self.render(false);
        if self.is_loaded(si, r, c) || (initial.is_some() && !self.truncated) {
            return self.start_edit(initial.as_deref(), false);
        }
        self.load_tile(si, r / TILE_R, c / TILE_C);
        let this = self.clone();
        self.defer(async move {
            for _ in 0..300 {
                if this.destroyed.get() || this.active_cell.get() != Some((r, c)) || this.active.get() != si {
                    return;
                }
                if this.is_loaded(si, r, c) {
                    return this.start_edit(initial.as_deref(), false);
                }
                sleep(10).await;
            }
        });
    }

    fn select_all(self: &Rc<Self>) {
        let (rows, cols) = self.data_dims();
        self.set_sel(self.active_cell.get().unwrap_or_default(), (0, 0), (rows - 1, cols - 1));
    }

    /// Ctrl+arrow: to the end of the filled cells, or over empty ones to the next filled cell.
    fn jump(self: &Rc<Self>, dr: isize, dc: isize, extend: bool) {
        let Some((anchor, head)) = self.sel_range.get() else { return };
        let (r, c) = if extend { head } else { self.active_cell.get().unwrap_or(anchor) };
        let (rows, cols) = self.data_dims();
        let down = dr != 0;
        let (pos, end, fixed) = if down { (r, rows - 1, c) } else { (c, cols - 1, r) };
        let ahead = dr + dc > 0;
        if (ahead && pos >= end) || (!ahead && pos == 0) {
            return self.step(0, 0, extend);
        }
        let si = self.active.get();
        let this = self.clone();
        self.defer(async move {
            const CHUNK: usize = 500;
            let mut known: HashMap<usize, HashSet<usize>> = HashMap::new();
            let mut at = pos;
            let mut run = None; // whether the cells passed so far are filled
            loop {
                let next = if ahead { at + 1 } else { at - 1 };
                let mut filled = [false; 2];
                for (f, i) in filled.iter_mut().zip([at, next]) {
                    let k = i / CHUNK;
                    if !known.contains_key(&k) {
                        let (a, b) = (k * CHUNK, k * CHUNK + CHUNK - 1);
                        let res = if down { this.read_range(si, a, fixed, b, fixed).await } else { this.read_range(si, fixed, a, fixed, b).await };
                        let Ok(cells) = res else { return };
                        known.insert(k, cells.into_keys().map(|(r, c)| if down { r } else { c }).collect());
                    }
                    *f = known[&k].contains(&i);
                }
                let run = *run.get_or_insert(filled[0] && filled[1]);
                if run && !filled[1] {
                    break;
                }
                at = next;
                if (!run && filled[1]) || at == 0 || at == end {
                    break;
                }
            }
            // A click in the meantime wins.
            if !this.destroyed.get() && this.active.get() == si && this.sel_range.get() == Some((anchor, head)) {
                let (r, c) = if down { (at, fixed) } else { (fixed, at) };
                this.go(r, c, extend);
            }
        });
    }

    fn read_failed(&self, e: String) {
        toast(format!("Could not read the cells: {e}"), "error");
    }

    fn copy(self: &Rc<Self>, cut: bool) {
        let Some((r0, c0, r1, c1)) = self.selected() else { return };
        let (rows, cols) = (r1 - r0 + 1, c1 - c0 + 1);
        if rows * cols > MAX_COPY {
            return toast("Too many cells to copy at once", "error");
        }
        let si = self.active.get();
        let this = self.clone();
        self.defer(async move {
            let cells = match this.read_range(si, r0, c0, r1, c1).await {
                Ok(v) => v,
                Err(e) => return this.read_failed(e),
            };
            let text = to_tsv((r0..=r1).map(|r| (c0..=c1).map(|c| cells.get(&(r, c)).map(|v| v.shown.clone()).unwrap_or_default()).collect()));
            if !copy_text(&text).await {
                if rows * cols > MAX_STATS {
                    // The browser only allows it for a few seconds after the key press.
                    toast("Too many cells to copy at once", "error");
                }
                return;
            }
            if cut {
                this.clear(si, cells);
            } else if rows * cols > 1 {
                toast(format!("Copied {rows} × {cols} cells"), "info");
            }
        });
    }

    fn clear(self: &Rc<Self>, si: usize, cells: BTreeMap<Pos, Read>) {
        self.change(si, cells.into_iter().map(|((r, c), v)| (r, c, v.raw, String::new())).collect());
    }

    fn clear_selected(self: &Rc<Self>) {
        let Some((r0, c0, r1, c1)) = self.selected() else { return };
        let si = self.active.get();
        let this = self.clone();
        self.defer(async move {
            match this.read_range(si, r0, c0, r1, c1).await {
                Ok(cells) => this.clear(si, cells),
                Err(e) => this.read_failed(e),
            }
        });
    }

    /// Paste cells from the clipboard at the selection; a single value fills all of it.
    fn paste(self: &Rc<Self>, text: String) {
        let Some((a, b)) = self.sel_range.get().filter(|_| self.can_edit_cell && !text.is_empty()) else { return };
        let (r0, c0, mut r1, mut c1) = norm_range(a, b);
        let rows = from_tsv(&text);
        let single = rows.len() == 1 && rows[0].len() == 1;
        if !single {
            r1 = r0 + rows.len() - 1;
            c1 = c0 + rows.iter().map(Vec::len).max().unwrap_or(1) - 1;
        }
        if r1 > LAST_ROW || c1 > LAST_COL {
            return toast("The pasted cells do not fit below or beside the selected cell", "error");
        }
        if (r1 - r0 + 1) * (c1 - c0 + 1) > MAX_PASTE {
            return toast("Too many cells to paste at once", "error");
        }
        let si = self.active.get();
        let this = self.clone();
        self.defer(async move {
            let old = match this.read_range(si, r0, c0, r1, c1).await {
                Ok(v) => v,
                Err(e) => return this.read_failed(e),
            };
            let before = |k: Pos| old.get(&k).map(|v| v.raw.clone()).unwrap_or_default();
            let cells = if single {
                let v = &rows[0][0];
                (r0..=r1).flat_map(|r| (c0..=c1).map(move |c| (r, c))).map(|k| (k.0, k.1, before(k), v.clone())).collect()
            } else {
                rows.into_iter()
                    .enumerate()
                    .flat_map(|(i, row)| row.into_iter().enumerate().map(move |(j, v)| (r0 + i, c0 + j, v)))
                    .map(|(r, c, v)| (r, c, before((r, c)), v))
                    .collect()
            };
            this.change(si, cells);
            if this.active.get() == si {
                this.set_sel((r0, c0), (r0, c0), (r1, c1));
            }
        });
    }

    // ---- mouse

    fn on_mousedown(self: &Rc<Self>, e: &Event) {
        let (Some(m), Some(el)) = (e.dyn_ref::<MouseEvent>(), e.target().and_then(|t| t.dyn_into::<Element>().ok())) else { return };
        if m.button() != 0 {
            return;
        }
        let Some(cell) = el.closest("td[data-r], th").ok().flatten() else { return };
        // The focus is set here, and dragging must not select text.
        e.prevent_default();
        self.end_edit(true);
        self.focus_grid();
        self.pointer.set((m.client_x() as f64, m.client_y() as f64));
        let (r, c) = (data(&cell, "data-r"), data(&cell, "data-c"));
        let (rows, cols) = self.dims();
        let (rows_used, cols_used) = self.data_dims();
        let sel = self.sel_range.get().filter(|_| m.shift_key());
        let active = self.active_cell.get().unwrap_or_default();
        match (r, c) {
            (None, Some(c)) if el.class_list().contains("col-grip") => {
                // Its left edge is the right edge of the column before.
                let c = if el.class_list().contains("before") { c.saturating_sub(1) } else { c };
                if m.detail() >= 2 {
                    self.fit_column(c);
                } else {
                    self.drag.set(Some(Drag::Resize { c, x: m.client_x() as f64, w: self.col_w(c) }));
                    let _ = self.scroll.class_list().add_1("resizing");
                }
            }
            (None, Some(c)) => {
                let from = sel.map_or(c, |(a, _)| a.1);
                self.set_sel((0, from), (0, from), (rows_used - 1, c));
                self.drag.set(Some(Drag::Cols));
            }
            (Some(r), None) => {
                let from = sel.map_or(r, |(a, _)| a.0);
                self.set_sel((from, 0), (from, 0), (r, cols_used - 1));
                self.drag.set(Some(Drag::Rows));
            }
            (Some(r), Some(c)) => {
                if r >= rows || c >= cols {
                    return;
                }
                if m.detail() == 2 && !m.shift_key() && active == (r, c) && self.can_edit_cell {
                    if self.queue.borrow().is_none() {
                        self.open_editor(None);
                    }
                    return;
                }
                match sel {
                    Some((a, _)) => self.set_sel(active, a, (r, c)),
                    None => self.set_sel((r, c), (r, c), (r, c)),
                }
                self.drag.set(Some(Drag::Cells));
            }
            (None, None) if cell.class_list().contains("corner") => self.select_all(),
            _ => {}
        }
    }

    fn on_mousemove(self: &Rc<Self>, m: &MouseEvent) {
        let Some(drag) = self.drag.get() else { return };
        if m.buttons() & 1 == 0 {
            return self.end_drag(); // released outside the window
        }
        self.pointer.set((m.client_x() as f64, m.client_y() as f64));
        if let Drag::Resize { c, x, w } = drag {
            let new = (w + m.client_x() as f64 - x).clamp(MIN_COL_W, MAX_COL_W);
            if new != self.col_w(c) {
                self.widths.borrow_mut().insert(c, new);
                self.force.set(true);
                self.on_scroll();
            }
        } else {
            self.drag_select(drag);
        }
    }

    fn end_drag(&self) {
        if let Some(Drag::Resize { .. }) = self.drag.take() {
            self.store_widths();
        }
        let _ = self.scroll.class_list().remove_1("resizing");
    }

    /// Extend the selection to the pointer; scroll while it is outside the cells.
    fn drag_select(self: &Rc<Self>, drag: Drag) {
        let Some((anchor, head)) = self.sel_range.get() else { return };
        let rect = self.scroll.get_bounding_client_rect();
        let (x, y) = (self.pointer.get().0 - rect.left(), self.pointer.get().1 - rect.top());
        let head_h = self.thead.offset_height() as f64;
        let (w, h) = (self.scroll.client_width() as f64, self.scroll.client_height() as f64);
        let past = |v: f64, lo: f64, hi: f64| if v < lo { v - lo } else if v > hi { v - hi } else { 0.0 };
        let dx = if matches!(drag, Drag::Rows) { 0.0 } else { past(x, self.head_w(), w) };
        let dy = if matches!(drag, Drag::Cols) { 0.0 } else { past(y, head_h, h) };
        let speed = |d: f64| (d / 2.0).clamp(-60.0, 60.0).round() as i32;
        if dx != 0.0 || dy != 0.0 {
            self.scroll.set_scroll_left(self.scroll.scroll_left() + speed(dx));
            self.scroll.set_scroll_top(self.scroll.scroll_top() + speed(dy));
            self.on_scroll(); // and again in the next frame
        }
        let (rows, cols) = self.dims();
        let c = self.col_at(self.scroll.scroll_left() as f64 + x.clamp(self.head_w(), w - 1.0) - self.head_w()).min(cols - 1);
        let r = (((self.scroll.scroll_top() as f64 + y.clamp(head_h, h - 1.0) - head_h) / self.row_h.get()) as usize).min(rows - 1);
        let to = match drag {
            Drag::Cols => (head.0, c),
            Drag::Rows => (r, head.1),
            _ => (r, c),
        };
        if to != head {
            self.set_sel(self.active_cell.get().unwrap_or(anchor), anchor, to);
        }
    }

    /// One animation frame after scrolling or dragging.
    fn frame(self: &Rc<Self>) {
        self.render(self.force.take());
        match self.drag.get() {
            None | Some(Drag::Resize { .. }) => {}
            Some(d) => self.drag_select(d),
        }
    }

    // ---- find

    fn emit_find(&self) -> FindCount {
        let res = {
            let f = self.find.borrow();
            FindCount { current: if f.hits.is_empty() { 0 } else { f.idx.map_or(0, |i| i + 1) }, total: f.hits.len() }
        };
        (self.on_find_count)(res);
        res
    }

    fn repaint_hits(&self) {
        let f = self.find.borrow();
        for (k, td) in self.td_index.borrow().iter() {
            let cl = td.class_list();
            let _ = cl.toggle_with_force("nd-cell-hit", f.set.contains(k));
            let _ = cl.toggle_with_force("nd-cell-active", f.active == Some(*k));
        }
    }

    fn clear_cell_find(&self) -> FindCount {
        self.find_seq.set(self.find_seq.get() + 1);
        *self.find.borrow_mut() = FindState::default();
        self.repaint_hits();
        self.emit_find()
    }

    fn set_active_hit(self: &Rc<Self>, idx: isize) {
        let hit = {
            let mut f = self.find.borrow_mut();
            let n = f.hits.len() as isize;
            if n == 0 {
                f.idx = None;
                f.active = None;
                None
            } else {
                let i = ((idx % n) + n) % n;
                f.idx = Some(i as usize);
                let h = f.hits[i as usize];
                f.active = Some(h);
                Some(h)
            }
        };
        match hit {
            None => self.repaint_hits(),
            Some((r, c)) => {
                self.ensure_visible(r, c, true);
                self.render(false);
                self.repaint_hits();
            }
        }
    }

    async fn find_cells(self: Rc<Self>, query: String, forward: bool, again: bool) -> FindCount {
        if query.is_empty() {
            return self.clear_cell_find();
        }
        let repeat = {
            let f = self.find.borrow();
            again && f.query == query && !f.hits.is_empty()
        };
        if repeat {
            let cur = self.find.borrow().idx.map_or(0, |i| i as isize);
            self.set_active_hit(cur + if forward { 1 } else { -1 });
            return self.emit_find();
        }
        let seq = self.find_seq.get() + 1;
        self.find_seq.set(seq);
        let si = self.active.get();
        let path = self.path.borrow().clone();
        let mut found: Vec<(usize, usize)> = match invoke::<_, Vec<[usize; 2]>>(
            "search_sheet",
            &SearchArgs { root: self.root, path: &path, sheet_index: si, query: &query },
        )
        .await
        {
            Ok(v) => v.into_iter().map(|[r, c]| (r, c)).collect(),
            Err(err) => {
                (self.set_status)(format!("Find failed: {err}"));
                Vec::new()
            }
        };
        if self.destroyed.get() || seq != self.find_seq.get() || si != self.active.get() {
            return self.emit_find();
        }
        // Unsaved edits win over what is on disk.
        if let Some(ed) = self.edits.borrow().get(&si).filter(|m| !m.is_empty()) {
            let ql = query.to_lowercase();
            found.retain(|k| !ed.contains_key(k));
            for (k, v) in ed {
                if v.to_lowercase().contains(&ql) {
                    found.push(*k);
                }
            }
            found.sort();
        }
        {
            let mut f = self.find.borrow_mut();
            f.query = query;
            f.set = found.iter().copied().collect();
            f.hits = found;
        }
        let n = self.find.borrow().hits.len();
        if n > 0 {
            self.set_active_hit(if forward { 0 } else { n as isize - 1 });
        } else {
            self.find.borrow_mut().active = None;
            self.repaint_hits();
        }
        self.emit_find()
    }

    // ---- save

    /// (sheet, row, column, value) of every unsaved cell.
    fn edited_cells(&self) -> Vec<(usize, usize, usize, String)> {
        let edits = self.edits.borrow();
        let mut v = Vec::new();
        let mut keys: Vec<_> = edits.keys().copied().collect();
        keys.sort();
        for si in keys {
            for (&(r, c), val) in &edits[&si] {
                v.push((si, r, c, val.clone()));
            }
        }
        v
    }

    fn as_edits(&self, cells: &[(usize, usize, usize, String)]) -> Vec<SheetEdit> {
        let sheets = self.sheets.borrow();
        cells.iter().map(|(si, r, c, v)| SheetEdit { sheet: sheets[*si].name.clone(), r: *r, c: *c, value: v.clone() }).collect()
    }

    /// The unsaved cells, with what is typed but not committed yet, for crash recovery.
    fn recovery_draft(&self) -> Option<DraftContent> {
        let mut cells = self.edited_cells();
        if let Some((r, c, val)) = self.draft().filter(|_| self.writable) {
            let si = self.active.get();
            cells.retain(|x| (x.0, x.1, x.2) != (si, r, c));
            cells.push((si, r, c, val));
        }
        (!cells.is_empty()).then(|| DraftContent::Sheet { edits: self.as_edits(&cells) })
    }

    /// The file as it is on disk now, with the unsaved cells, as a new file.
    async fn save_copy(self: Rc<Self>, to: String) -> Result<(), String> {
        self.flush_draft();
        let edits = self.as_edits(&self.edited_cells());
        let path = self.path.borrow().clone();
        let args = WriteArgs { root: self.root, path: &path, edits: &edits, expected: "", copy_to: Some(&to) };
        invoke::<_, String>("write_sheet", &args).await.map(|_| ())
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.writable {
            return Ok(false);
        }
        let turn = self.disk.turn().await;
        // A cell being edited is saved as typed so far, and stays open.
        self.flush_draft();
        let saved = self.edited_cells();
        if saved.is_empty() {
            (self.on_dirty)(false);
            return Ok(true);
        }
        let changes = self.as_edits(&saved);
        let path = self.path.borrow().clone();
        let root = self.root;
        let args = |expected: String| {
            let (path, changes) = (&path, &changes);
            async move {
                let args = WriteArgs { root, path, edits: changes, expected: &expected, copy_to: None };
                invoke::<_, String>("write_sheet", &args).await
            }
        };
        self.saving.set(true);
        let res = self.disk.save(&path, args).await;
        self.saving.set(false);
        res?;
        drop(turn);
        if self.destroyed.get() {
            return Ok(true);
        }
        // Patch tiles already loaded; tiles fetched later come from the re-read file.
        for (si, r, c, val) in &saved {
            let (si, r, c) = (*si, *r, *c);
            if !val.is_empty() {
                let mut sheets = self.sheets.borrow_mut();
                let s = &mut sheets[si];
                if r + 1 > s.rows {
                    s.rows = r + 1;
                }
                if c + 1 > s.cols {
                    s.cols = c + 1;
                }
            }
            let mut tiles = self.tiles.borrow_mut();
            let Some((_, Tile::Loaded(m))) = tiles.map.get_mut(&(si, r / TILE_R, c / TILE_C)) else { continue };
            if val.is_empty() {
                m.remove(&(r, c));
            } else if let Some(f) = val.strip_prefix('=') {
                m.insert((r, c), SheetCell { r, c, value: String::new(), formula: Some(f.to_string()), kind: "string".into() });
            } else {
                let is_num = !val.trim().is_empty() && js_is_number(val);
                let low = val.trim().to_lowercase();
                let kind = if is_num {
                    "number"
                } else if low == "true" || low == "false" {
                    "bool"
                } else {
                    "string"
                };
                m.insert((r, c), SheetCell { r, c, value: val.clone(), formula: None, kind: kind.into() });
            }
        }
        // Drop what was written; anything typed while the write was in flight stays unsaved.
        let still_dirty = {
            let mut edits = self.edits.borrow_mut();
            for (si, r, c, val) in &saved {
                if let Some(m) = edits.get_mut(si) {
                    if m.get(&(*r, *c)) == Some(val) {
                        m.remove(&(*r, *c));
                    }
                }
            }
            edits.retain(|_, m| !m.is_empty());
            !edits.is_empty()
        } || self.draft_pending();
        (self.on_dirty)(still_dirty);
        self.render(true);
        Ok(true)
    }

    // ---- lifecycle

    fn listen(&self, target: &EventTarget, name: &'static str, passive: bool, f: impl FnMut(Event) + 'static) {
        let cb = Closure::<dyn FnMut(Event)>::new(f);
        if passive {
            let opts = web_sys::AddEventListenerOptions::new();
            opts.set_passive(true);
            let _ = target.add_event_listener_with_callback_and_add_event_listener_options(name, cb.as_ref().unchecked_ref(), &opts);
        } else {
            let _ = target.add_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        }
        self.listeners.borrow_mut().push((target.clone(), name, cb));
    }

    fn destroy(&self) {
        self.destroyed.set(true);
        if let Some(id) = self.raf.take() {
            let _ = self.window.cancel_animation_frame(id);
        }
        if let Some(ro) = self.observer.borrow_mut().take() {
            ro.disconnect();
        }
        for (t, name, cb) in self.listeners.borrow_mut().drain(..) {
            let _ = t.remove_event_listener_with_callback(name, cb.as_ref().unchecked_ref());
        }
        self.raf_cb.borrow_mut().take();
        self.ro_cb.borrow_mut().take();
    }
}

/// None while an input method composes a character.
fn key_of(k: &KeyboardEvent) -> Option<Key> {
    let mut key = k.key();
    if key == "Unidentified" && k.code() == "Tab" {
        key = "Tab".into(); // Shift+Tab in WebKitGTK
    }
    if k.is_composing() || matches!(key.as_str(), "Dead" | "Process") {
        return None;
    }
    // AltGr counts as Ctrl+Alt on some systems.
    let alt_graph = k.get_modifier_state("AltGraph");
    Some(Key { key, ctrl: (k.ctrl_key() || k.meta_key()) && !alt_graph, shift: k.shift_key(), alt: k.alt_key() && !alt_graph })
}

/// Copy to the clipboard; says so when it doesn't work.
async fn copy_text(text: &str) -> bool {
    let write = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w.navigator(), &"clipboard".into()).ok())
        .and_then(|cb| js_call(&cb, "writeText", &[text.into()]))
        .and_then(|p| p.dyn_into::<js_sys::Promise>().ok());
    let ok = match write {
        Some(p) => wasm_bindgen_futures::JsFuture::from(p).await.is_ok(),
        None => false,
    };
    if !ok {
        toast("Can't use the clipboard", "error");
    }
    ok
}

/// Wire up one open workbook: build `Sh`, listeners, first render, and the viewer API.
fn setup(ctx: &ViewerCtx, wrap: &HtmlElement, info: BookInfo, path: String) -> Rc<Sh> {
    let writable = info.writable;
    let version = info.version.clone();
    let info_truncated = info.truncated;
    let format = if info.format.is_empty() { ext_of(&path) } else { info.format.clone() }.to_uppercase();
    let can_edit_cell = ctx.edit && writable;
    let sheets: Vec<SheetMeta> = if info.sheets.is_empty() {
        vec![SheetMeta { name: "Sheet1".into(), rows: 0, cols: 0 }]
    } else {
        info.sheets.into_iter().map(|s| SheetMeta { name: s.name, rows: s.total_rows, cols: s.total_cols }).collect()
    };

    let badge = if can_edit_cell {
        r#"<span class="note-badge edit">Editing</span><span class="muted">Type to replace a cell, double-click or F2 to change it.</span>"#.to_string()
    } else if !writable {
        let f = if format.is_empty() { "Legacy".to_string() } else { format.clone() };
        format!(r#"<span class="note-badge">Read-only</span><span class="muted">{} spreadsheets are view-only — use “Open externally” to edit.</span>"#, esc(&f))
    } else {
        format!(r#"<span class="muted">{} sheet{}</span>"#, sheets.len(), if sheets.len() > 1 { "s" } else { "" })
    };
    let trunc = if info.truncated { r#"<span class="muted">· Very large workbook: only the first part is shown.</span>"# } else { "" };

    let q = |sel: &str| -> HtmlElement { wrap.query_selector(sel).ok().flatten().expect("sheet skeleton").unchecked_into() };
    let sub_tb = q(".sub-toolbar");
    sub_tb.set_inner_html(&format!("{badge}{trunc}"));
    let cell_ref_el = q(".sheet-cell-ref");
    let formula_input: HtmlTextAreaElement = q(".sheet-formula-input").unchecked_into();
    formula_input.set_read_only(!can_edit_cell);
    formula_input.set_placeholder(if can_edit_cell { "Value or =formula" } else { "" });

    // 5D: "Copy as LaTeX" button using booktabs bridge (`sheet_range_to_latex`).
    let latex_btn: Option<HtmlElement> = sub_tb.owner_document().and_then(|doc| {
        let btn = doc.create_element("button").ok()?;
        btn.set_class_name("btn small sheet-latex-btn");
        btn.set_text_content(Some("Copy as LaTeX"));
        let _ = btn.set_attribute("title", "Copy active sheet range (up to 50 rows) as a LaTeX booktabs table");
        let _ = sub_tb.append_child(&btn);
        Some(btn.unchecked_into())
    });

    let window = web_sys::window().expect("window");
    let sh = Rc::new(Sh {
        root: ctx.root,
        writable,
        can_edit_cell,
        truncated: info_truncated,
        on_dirty: ctx.on_dirty.clone(),
        on_find_count: ctx.on_find_count.clone(),
        set_status: ctx.set_status.clone(),
        doc: window.document().expect("document"),
        window: window.clone(),
        scroll: q(".sheet-scroll"),
        table: q("table"),
        colgroup: q("colgroup"),
        thead: q("thead"),
        tbody: q("tbody"),
        tabs: q(".sheet-tabs"),
        cell_ref_el,
        formula_input,
        editor: q(".sheet-editor").unchecked_into(),
        stats: q(".sheet-stats"),
        latex_btn: latex_btn.clone(),
        path: RefCell::new(path),
        disk: Disk::new(ctx.root, version, false),
        sheets: RefCell::new(sheets),
        edits: RefCell::new(HashMap::new()),
        edit_dims: RefCell::new(HashMap::new()),
        editing: RefCell::new(None),
        saving: Cell::new(false),
        undo: RefCell::new(Vec::new()),
        redo: RefCell::new(Vec::new()),
        queue: RefCell::new(None),
        replaying: Cell::new(false),
        widths: RefCell::new(BTreeMap::new()),
        drag: Cell::new(None),
        pointer: Cell::new((0.0, 0.0)),
        force: Cell::new(false),
        stats_seq: Cell::new(0),
        tiles: RefCell::new(Tiles::default()),
        destroyed: Cell::new(false),
        active: Cell::new(0),
        active_cell: Cell::new(Some((0, 0))),
        sel_range: Cell::new(Some(((0, 0), (0, 0)))),
        painted: Cell::new((None, None)),
        extra_rows: Cell::new(0),
        row_h: Cell::new(ROW_H),
        win: Cell::new(None),
        td_index: RefCell::new(HashMap::new()),
        find: RefCell::new(FindState::default()),
        find_seq: Cell::new(0),
        raf: Cell::new(None),
        raf_cb: RefCell::new(None),
        observer: RefCell::new(None),
        ro_cb: RefCell::new(None),
        listeners: RefCell::new(Vec::new()),
    });

    // Closures hold a Weak so the only strong owners are the shell's API and the unmount hook.
    let weak: Weak<Sh> = Rc::downgrade(&sh);
    let w = |weak: &Weak<Sh>| weak.clone();

    // 5D: "Copy as LaTeX" button click handler (uses selected range when multi-cell, else sheet preview).
    if let Some(btn) = latex_btn.as_ref() {
        let wk = w(&weak);
        sh.listen(btn.unchecked_ref(), "click", false, move |_| {
            let Some(s) = wk.upgrade() else { return };
            let (root, path, sheet_name, range) = {
                let si = s.active.get();
                let sheets = s.sheets.borrow();
                let meta = sheets.get(si);
                let name = meta.map(|m| m.name.clone()).unwrap_or_else(|| "Sheet1".into());
                let rng = match s.sel_range.get() {
                    Some((a, b)) if a != b => {
                        let (r0, c0, r1, c1) = norm_range(a, b);
                        format!("{}:{}", cell_ref_label(r0, c0), cell_ref_label(r1, c1))
                    }
                    _ => {
                        let rows = meta.map(|m| m.rows).unwrap_or(1).clamp(1, 50);
                        let cols = meta.map(|m| m.cols).unwrap_or(1).clamp(1, 26);
                        format!("A1:{}{rows}", col_label(cols - 1))
                    }
                };
                (s.root, s.path.borrow().clone(), name, rng)
            };
            spawn_local(async move {
                match sheet_range_to_latex(root, &path, &sheet_name, &range).await {
                    Ok(tex) => {
                        if copy_text(&tex).await {
                            toast(format!("Copied {sheet_name}!{range} as a LaTeX table"), "info");
                        }
                    }
                    Err(e) => toast(format!("LaTeX export failed: {e}"), "error"),
                }
            });
        });
    }

    // Scroll: throttled with requestAnimationFrame.
    {
        let wk = w(&weak);
        *sh.raf_cb.borrow_mut() = Some(Closure::new(move || {
            if let Some(s) = wk.upgrade() {
                s.raf.set(None);
                s.frame();
            }
        }));
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "scroll", true, move |_| {
            if let Some(s) = wk.upgrade() {
                s.on_scroll();
            }
        });
    }
    // Resize.
    {
        let wk = w(&weak);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(s) = wk.upgrade() {
                s.render(false);
            }
        });
        if let Ok(ro) = ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            ro.observe(&sh.scroll);
            *sh.observer.borrow_mut() = Some(ro);
        }
        *sh.ro_cb.borrow_mut() = Some(cb);
    }
    // Sheet tabs (delegated).
    {
        let wk = w(&weak);
        sh.listen(sh.tabs.unchecked_ref(), "click", false, move |e| {
            let Some(s) = wk.upgrade() else { return };
            let Some(el) = e.target().and_then(|t| t.dyn_into::<Element>().ok()) else { return };
            let Some(b) = el.closest("button[data-i]").ok().flatten() else { return };
            if let Some(i) = b.get_attribute("data-i").and_then(|v| v.parse::<usize>().ok()) {
                s.select_sheet(i);
            }
        });
    }
    // Selecting with the mouse, and dragging column edges.
    {
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "mousedown", false, move |e| {
            if let Some(s) = wk.upgrade() {
                s.on_mousedown(&e);
            }
        });
        let wk = w(&weak);
        sh.listen(window.unchecked_ref(), "mousemove", true, move |e| {
            if let (Some(s), Some(m)) = (wk.upgrade(), e.dyn_ref::<MouseEvent>()) {
                s.on_mousemove(m);
            }
        });
        let wk = w(&weak);
        sh.listen(window.unchecked_ref(), "mouseup", true, move |_| {
            if let Some(s) = wk.upgrade() {
                s.end_drag();
            }
        });
    }
    // Keys, in the grid and in the text box over a cell.
    {
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "keydown", false, move |e| {
            let (Some(s), Some(k)) = (wk.upgrade(), e.dyn_ref::<KeyboardEvent>()) else { return };
            let k = match key_of(k) {
                Some(k) => k,
                // An input method or dead key composes a character: into an open text box.
                None => {
                    if s.editing.borrow().is_none() && s.queue.borrow().is_none() {
                        s.start_edit(Some(""), false);
                    }
                    return;
                }
            };
            let editing = s.editing.borrow().is_some();
            if k.ctrl && !k.shift && k.key.eq_ignore_ascii_case("v") && !editing && s.can_edit_cell {
                // The browser only pastes into a text box: the "paste" handler below takes it.
                let fo = web_sys::FocusOptions::new();
                fo.set_prevent_scroll(true);
                s.editor.set_value("");
                let _ = s.editor.focus_with_options(&fo);
                return;
            }
            let ours = !k.alt && (k.key.chars().count() > 1 || k.printable() || "acxzyACXZY".contains(&k.key)) && !matches!(k.key.as_str(), "Escape" | "F1" | "F11");
            if (ours && s.wait_turn(Input::Key(k.clone()))) || s.on_key(&k) {
                e.prevent_default();
            }
        });
    }
    if can_edit_cell {
        let wk = w(&weak);
        sh.listen(sh.editor.unchecked_ref(), "paste", false, move |e| {
            let Some(s) = wk.upgrade() else { return };
            if s.editing.borrow().is_some() {
                return; // text into the cell
            }
            e.prevent_default();
            let text = js_sys::Reflect::get(&e, &"clipboardData".into())
                .ok()
                .and_then(|d| d.dyn_into::<web_sys::DataTransfer>().ok())
                .and_then(|d| d.get_data("text/plain").ok())
                .unwrap_or_default();
            s.focus_grid();
            if s.queue.borrow().is_some() {
                s.wait_turn(Input::Paste(text));
            } else {
                s.paste(text);
            }
        });
        for in_bar in [false, true] {
            let el = sh.edit_box(in_bar).clone();
            let wk = w(&weak);
            sh.listen(el.unchecked_ref(), "input", false, move |_| {
                if let Some(s) = wk.upgrade() {
                    s.on_draft(in_bar);
                }
            });
            let wk = w(&weak);
            sh.listen(el.clone().unchecked_ref(), "blur", false, move |_| {
                let Some(s) = wk.upgrade() else { return };
                // Another window came to the front: the cell stays open.
                let kept = s.doc.active_element().is_some_and(|a| a == *s.edit_box(in_bar).unchecked_ref::<Element>());
                let mine = s.editing.borrow().as_ref().is_some_and(|e| e.in_bar == in_bar);
                if mine && !kept && !s.destroyed.get() {
                    s.end_edit(true);
                }
            });
        }
        let wk = w(&weak);
        sh.listen(sh.formula_input.unchecked_ref(), "focus", false, move |_| {
            if let Some(s) = wk.upgrade() {
                if s.editing.borrow().is_none() {
                    s.start_edit(None, true);
                }
            }
        });
        let wk = w(&weak);
        sh.listen(sh.formula_input.unchecked_ref(), "keydown", false, move |e| {
            let (Some(s), Some(k)) = (wk.upgrade(), e.dyn_ref::<KeyboardEvent>()) else { return };
            if key_of(k).is_some_and(|k| s.editor_key(&k)) {
                e.prevent_default();
            }
        });
    }

    // The page elements may be those of the file shown before.
    sh.scroll.set_scroll_top(0);
    sh.scroll.set_scroll_left(0);
    sh.stats.set_text_content(None);
    sh.load_widths();
    sh.render(true);
    sh.calibrate();
    sh.draw_tabs();
    sh.update_formula_bar();
    // Ready for the keyboard, unless the user is somewhere else (such as in the sidebar).
    if sh.doc.active_element().is_none_or(|a| a.tag_name() == "BODY" || sh.scroll.contains(Some(&a))) {
        sh.focus_grid();
    }

    let find_sh = sh.clone();
    let clear_sh = sh.clone();
    let save_sh = sh.clone();
    let path_sh = sh.clone();
    let copy_sh = sh.clone();
    let draft_sh = sh.clone();
    (ctx.register)(ViewerApi {
        can_edit: writable,
        find: Some(Rc::new(move |q, forward, again| -> LocalFuture<FindCount> {
            let s = find_sh.clone();
            Box::pin(async move {
                if s.destroyed.get() {
                    return FindCount::default();
                }
                s.find_cells(q, forward, again).await
            })
        })),
        clear_find: Some(Rc::new(move || {
            if !clear_sh.destroyed.get() {
                clear_sh.clear_cell_find();
            }
        })),
        save: Some(Rc::new(move || -> LocalFuture<Result<bool, String>> { Box::pin(save_sh.clone().save()) })),
        set_path: Some(Rc::new(move |p| *path_sh.path.borrow_mut() = p)),
        disk: Some(DiskApi {
            absorb: None,
            disk: sh.disk.clone(),
            mine: None,
            draft: Some(Rc::new(move || draft_sh.recovery_draft())),
            reload: None,
            can_remount: Rc::new(|| true),
            save_copy: Rc::new(move |to| Box::pin(copy_sh.clone().save_copy(to))),
        }),
        ..ViewerApi::default()
    });
    sh
}

#[component]
pub fn SheetView(ctx: ViewerCtx) -> impl IntoView {
    let wrap = NodeRef::<leptos::html::Div>::new();
    let destroyed = Rc::new(Cell::new(false));
    let holder: Rc<RefCell<Option<Rc<Sh>>>> = Rc::new(RefCell::new(None));

    let hook = SendWrapper::new((destroyed.clone(), holder.clone()));
    on_cleanup(move || {
        let (destroyed, holder) = &*hook;
        destroyed.set(true);
        if let Some(sh) = holder.borrow_mut().take() {
            sh.destroy();
        }
    });

    spawn_local(async move {
        let path = ctx.path.clone();
        let res = invoke::<_, BookInfo>("sheet_info", &PathArgs { root: ctx.root, path: &path }).await;
        if destroyed.get() {
            return;
        }
        let Some(wrap_el) = wrap.get_untracked() else { return };
        let wrap_el: HtmlElement = wrap_el.unchecked_into();
        match res {
            Ok(info) => {
                let sh = setup(&ctx, &wrap_el, info, path);
                *holder.borrow_mut() = Some(sh);
            }
            Err(e) => {
                (ctx.register)(ViewerApi::default());
                wrap_el.set_inner_html(&format!(
                    r#"<div class="empty-state"><h2>Couldn't open this file</h2><p class="muted">{}</p></div>"#,
                    esc(&e)
                ));
            }
        }
    });

    view! { <div class="sheet-wrap" node_ref=wrap inner_html=SKELETON></div> }
}

#[cfg(test)]
mod tests {
    use super::{from_tsv, to_tsv};

    #[test]
    fn copied_cells_paste_back_the_same() {
        let rows = vec![
            vec!["a".to_string(), "".into(), "say \"hi\"".into()],
            vec!["\"quoted\"".into(), "two\nlines".into(), "tab\there".into()],
            vec!["".into(), "".into(), "".into()],
        ];
        assert_eq!(from_tsv(&to_tsv(rows.clone().into_iter())), rows);
        assert_eq!(from_tsv("a\tb\r\nc\td\r\n"), [["a", "b"], ["c", "d"]]);
        assert_eq!(from_tsv("\"open\tx"), [["\"open", "x"]]);
        assert_eq!(from_tsv("\"a\" b\tc"), [["\"a\" b", "c"]]);
        assert_eq!(from_tsv(""), [[""]]);
    }
}
