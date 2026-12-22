//! Spreadsheet viewer/editor (port of `sheetView` in `ui/viewers.js`).
//!
//! Virtualized grid: only the visible rows and columns (plus an overscan margin) are in the DOM,
//! with spacer rows/columns standing in for the rest. Cells come from Rust in tiles
//! (`read_sheet_window`); Rust keeps the parsed workbook cached while the file is unchanged.
//!
//! Each window is built as one HTML string and set with `innerHTML` (one reactive node per cell
//! would defeat the point of the virtualization), so the component itself only renders the
//! static `.sheet-wrap` skeleton and then drives the DOM imperatively through [`Sh`].
//! Every `RefCell` borrow in `Sh` is short and never held across a DOM call that can fire
//! `focusout` (removing or blurring the focused cell re-enters the handlers below).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::{Rc, Weak};

use leptos::prelude::*;
use leptos::__reexports::send_wrapper::SendWrapper;
use leptos::task::spawn_local;
use notedeck_types::{DraftContent, BookInfo, SheetCell, SheetEdit};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Document, Element, Event, EventTarget, HtmlElement, HtmlInputElement, KeyboardEvent, MouseEvent, ResizeObserver, Window};

use super::disk::{Disk, DiskApi};
use super::{FindCount, LocalFuture, ViewerApi, ViewerCtx};
use crate::tauri::{invoke, sheet_range_to_latex};
use crate::util::{esc, ext_of, toast};

const ROW_H: f64 = 26.0;
const COL_W: f64 = 112.0;
const HEAD_W: f64 = 56.0;
const TILE_R: usize = 100;
const TILE_C: usize = 50;
const MAX_TILES: usize = 300;
const OVERSCAN_R: usize = 20;
const OVERSCAN_C: usize = 4;

const SKELETON: &str = r#"<div class="sub-toolbar"></div><div class="sheet-formula-bar"><span class="sheet-cell-ref">A1</span><span class="sheet-fx">fx</span><input class="sheet-formula-input" type="text" spellcheck="false" autocomplete="off" placeholder="Select a cell"/></div><div class="sheet-scroll"><table class="grid virtual"><colgroup></colgroup><thead></thead><tbody></tbody></table></div><div class="sheet-tabs"></div>"#;

fn cell_ref_label(r: usize, c: usize) -> String {
    format!("{}{}", col_label(c), r + 1)
}

fn norm_range(a: (usize, usize), b: (usize, usize)) -> (usize, usize, usize, usize) {
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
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
    formula_input: HtmlInputElement,
    latex_btn: Option<HtmlElement>,

    path: RefCell<String>,
    disk: Rc<Disk>,
    sheets: RefCell<Vec<SheetMeta>>,
    /// sheet index -> (row, col) -> raw edited value
    edits: RefCell<HashMap<usize, BTreeMap<(usize, usize), String>>>,
    tiles: RefCell<Tiles>,
    destroyed: Cell<bool>,
    active: Cell<usize>,
    active_cell: Cell<Option<(usize, usize)>>,
    sel_range: Cell<Option<((usize, usize), (usize, usize))>>,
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

/// The `td[data-r]` an event came from, with its cell coordinates.
fn cell_of(e: &Event) -> Option<(HtmlElement, usize, usize)> {
    let el = e.target()?.dyn_into::<Element>().ok()?;
    let td = el.closest("td[data-r]").ok()??;
    let r = td.get_attribute("data-r")?.parse().ok()?;
    let c = td.get_attribute("data-c")?.parse().ok()?;
    Some((td.unchecked_into(), r, c))
}

impl Sh {
    fn dims(&self) -> (usize, usize) {
        let sheets = self.sheets.borrow();
        let s = &sheets[self.active.get()];
        let ce = self.can_edit_cell;
        (s.rows.max(1) + if ce { 20 + self.extra_rows.get() } else { 0 }, s.cols.max(if ce { 9 } else { 1 }))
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

    fn sel_cls(&self, k: (usize, usize)) -> &'static str {
        let is_active = self.active_cell.get() == Some(k);
        let in_range = self.sel_range.get().is_some_and(|(a, b)| {
            let (r0, c0, r1, c1) = norm_range(a, b);
            k.0 >= r0 && k.0 <= r1 && k.1 >= c0 && k.1 <= c1 && (r0 != r1 || c0 != c1)
        });
        match (is_active, in_range) {
            (true, true) => " active in-range",
            (true, false) => " active",
            (false, true) => " in-range",
            (false, false) => "",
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
            let d = self.cell_display(si, r, c);
            if self.doc.active_element().as_deref() != Some(self.formula_input.unchecked_ref::<Element>()) {
                self.formula_input.set_value(&d.raw_edit);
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

    fn repaint_selection(&self) {
        for (k, td) in self.td_index.borrow().iter() {
            let cl = td.class_list();
            let is_active = self.active_cell.get() == Some(*k);
            let in_range = self.sel_range.get().is_some_and(|(a, b)| {
                let (r0, c0, r1, c1) = norm_range(a, b);
                k.0 >= r0 && k.0 <= r1 && k.1 >= c0 && k.1 <= c1 && (r0 != r1 || c0 != c1)
            });
            let _ = cl.toggle_with_force("active", is_active);
            let _ = cl.toggle_with_force("in-range", in_range);
        }
    }

    fn select_cell(&self, r: usize, c: usize, extend: bool) {
        let prev_anchor = self.sel_range.get().map(|(a, _)| a);
        self.active_cell.set(Some((r, c)));
        if extend {
            let anchor = prev_anchor.unwrap_or((r, c));
            self.sel_range.set(Some((anchor, (r, c))));
        } else {
            self.sel_range.set(Some(((r, c), (r, c))));
        }
        self.repaint_selection();
        self.update_formula_bar();
    }

    fn set_td(&self, td: &HtmlElement, r: usize, c: usize) {
        let d = self.cell_display(self.active.get(), r, c);
        td.set_text_content(Some(&d.txt));
        let hit = {
            let f = self.find.borrow();
            self.hit_cls(&f, (r, c))
        };
        let sel = self.sel_cls((r, c));
        td.set_class_name(&format!("{}{}{}", d.cls, hit, sel));
        if d.title.is_empty() {
            let _ = td.remove_attribute("title");
        } else {
            let _ = td.set_attribute("title", &d.title);
        }
    }

    /// Fill freshly loaded cells into the rendered window, leaving a focused cell alone.
    fn fill_tile(&self, tr: usize, tc: usize) {
        let Some(win) = self.win.get() else { return };
        if win.si != self.active.get() {
            return;
        }
        let ra = win.r0.max(tr * TILE_R);
        let rb = win.r1.min((tr + 1) * TILE_R);
        let ca = win.c0.max(tc * TILE_C);
        let cb = win.c1.min((tc + 1) * TILE_C);
        let focused = self.doc.active_element();
        for r in ra..rb {
            for c in ca..cb {
                let td = self.td_index.borrow().get(&(r, c)).cloned();
                if let Some(td) = td {
                    if focused.as_ref().map_or(true, |f| f != td.unchecked_ref::<Element>()) {
                        self.set_td(&td, r, c);
                    }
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
        let view_w = COL_W.max(cw - HEAD_W);
        (
            rows.min((top / row_h).floor().max(0.0) as usize),
            rows.min(((top + view_h) / row_h).ceil().max(0.0) as usize),
            cols.min((left / COL_W).floor().max(0.0) as usize),
            cols.min(((left + view_w) / COL_W).ceil().max(0.0) as usize),
        )
    }

    fn ensure_visible(&self, r: usize, c: usize, center: bool) {
        let row_h = self.row_h.get();
        let head_h = match self.thead.offset_height() {
            0 => row_h,
            h => h as f64,
        };
        let view_h = self.scroll.client_height() as f64 - head_h;
        let view_w = self.scroll.client_width() as f64 - HEAD_W;
        let y = r as f64 * row_h;
        let x = c as f64 * COL_W;
        let top = self.scroll.scroll_top() as f64;
        let left = self.scroll.scroll_left() as f64;
        if center {
            self.scroll.set_scroll_top((y - (view_h - row_h) / 2.0).max(0.0).round() as i32);
            self.scroll.set_scroll_left((x - (view_w - COL_W) / 2.0).max(0.0).round() as i32);
            return;
        }
        if y < top {
            self.scroll.set_scroll_top(y.floor() as i32);
        } else if y + row_h > top + view_h {
            self.scroll.set_scroll_top((y + row_h - view_h).ceil() as i32);
        }
        if x < left {
            self.scroll.set_scroll_left(x.floor() as i32);
        } else if x + COL_W > left + view_w {
            self.scroll.set_scroll_left((x + COL_W - view_w).ceil() as i32);
        }
    }

    // ---- render

    /// The cell being edited (it is rebuilt by `render`): coordinates and what was typed.
    fn focused_draft(&self) -> Option<(usize, usize, String)> {
        let active = self.doc.active_element()?;
        let td = active.closest("td[data-r]").ok()??;
        if !self.tbody.contains(Some(&td)) {
            return None;
        }
        let r = td.get_attribute("data-r")?.parse().ok()?;
        let c = td.get_attribute("data-c")?.parse().ok()?;
        Some((r, c, td.text_content().unwrap_or_default()))
    }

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
        let draft = self.focused_draft();

        let row_h = self.row_h.get();
        let r0 = vr0.saturating_sub(OVERSCAN_R);
        let r1 = rows.min(vr1 + OVERSCAN_R);
        let c0 = vc0.saturating_sub(OVERSCAN_C);
        let c1 = cols.min(vc1 + OVERSCAN_C);
        self.win.set(Some(Win { si: active, r0, r1, c0, c1 }));

        let pad_l = c0 as f64 * COL_W;
        let pad_r = (cols - c1) as f64 * COL_W;
        let _ = self.table.style().set_property("width", &format!("{}px", HEAD_W + cols as f64 * COL_W));

        let mut s = String::with_capacity(256);
        let _ = write!(s, r#"<col style="width:{HEAD_W}px">"#);
        if c0 > 0 {
            let _ = write!(s, r#"<col style="width:{pad_l}px">"#);
        }
        for _ in c0..c1 {
            let _ = write!(s, r#"<col style="width:{COL_W}px">"#);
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
            let _ = write!(head, "<th>{}</th>", col_label(c));
        }
        if cols > c1 {
            head.push_str(r#"<th class="pad"></th>"#);
        }
        head.push_str("</tr>");
        self.thead.set_inner_html(&head);

        let span = 1 + usize::from(c0 > 0) + (c1 - c0) + usize::from(cols > c1);
        let ce = if self.can_edit_cell { r#" contenteditable="plaintext-only""# } else { "" };
        let mut body = String::with_capacity((r1 - r0) * (c1 - c0) * 48 + 256);
        if r0 > 0 {
            let _ = write!(body, r#"<tr class="pad" style="height:{}px"><td class="pad" colspan="{span}"></td></tr>"#, r0 as f64 * row_h);
        }
        {
            let f = self.find.borrow();
            for r in r0..r1 {
                let _ = write!(body, "<tr><th>{}</th>", r + 1);
                if c0 > 0 {
                    body.push_str(r#"<td class="pad"></td>"#);
                }
                for c in c0..c1 {
                    let d = self.cell_display(active, r, c);
                    let _ = write!(body, r#"<td class="{}{}{}" data-r="{r}" data-c="{c}""#, d.cls, self.hit_cls(&f, (r, c)), self.sel_cls((r, c)));
                    if !d.title.is_empty() {
                        let _ = write!(body, r#" title="{}""#, esc(&d.title));
                    }
                    body.push_str(ce);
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
        // May fire `focusout` for a focused cell being replaced: no borrows are held here.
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

        for tr in (r0 / TILE_R)..=(r0.max(r1.saturating_sub(1)) / TILE_R) {
            for tc in (c0 / TILE_C)..=(c0.max(c1.saturating_sub(1)) / TILE_C) {
                self.load_tile(active, tr, tc);
            }
        }

        if let Some((r, c, text)) = draft {
            let td = self.td_index.borrow().get(&(r, c)).cloned();
            match td {
                Some(td) => {
                    let fo = web_sys::FocusOptions::new();
                    fo.set_prevent_scroll(true);
                    let _ = td.focus_with_options(&fo);
                    td.set_text_content(Some(&text));
                    if let Ok(Some(sel)) = self.window.get_selection() {
                        let _ = sel.select_all_children(&td);
                        let _ = sel.collapse_to_end();
                    }
                }
                None => {
                    self.commit_cell(r, c, &text);
                }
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
        if let Some(a) = self.doc.active_element().and_then(|e| e.dyn_into::<HtmlElement>().ok()) {
            let _ = a.blur();
        }
        self.active.set(i);
        self.active_cell.set(Some((0, 0)));
        self.sel_range.set(Some(((0, 0), (0, 0))));
        self.extra_rows.set(0);
        self.clear_cell_find();
        self.scroll.set_scroll_top(0);
        self.scroll.set_scroll_left(0);
        self.render(true);
        self.draw_tabs();
        self.update_formula_bar();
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

    /// Record an edit. False when the text equals what the cell already holds.
    fn commit_cell(&self, r: usize, c: usize, val: &str) -> bool {
        let si = self.active.get();
        if val == self.cell_display(si, r, c).raw_edit {
            return false;
        }
        self.edits.borrow_mut().entry(si).or_default().insert((r, c), val.to_string());
        (self.on_dirty)(true);
        true
    }

    fn focus_cell(self: &Rc<Self>, r: isize, c: isize) {
        let (rows, cols) = self.dims();
        if r < 0 || c < 0 || c as usize >= cols || r as usize >= rows {
            return;
        }
        let (r, c) = (r as usize, c as usize);
        if self.can_edit_cell && r >= rows - 1 {
            self.extra_rows.set(self.extra_rows.get() + 20);
        }
        self.ensure_visible(r, c, false);
        self.render(false);
        let td = self.td_index.borrow().get(&(r, c)).cloned();
        if let Some(td) = td {
            let _ = td.focus();
        }
        self.select_cell(r, c, false);
    }

    fn on_focusin(&self, e: &Event) {
        let Some((td, r, c)) = cell_of(e) else { return };
        let si = self.active.get();
        let edited = self.edits.borrow().get(&si).is_some_and(|m| m.contains_key(&(r, c)));
        if !edited {
            if let Some(Some(f)) = self.with_cell(si, r, c, |cell| cell_formula(cell).map(|f| if f.starts_with('=') { f.to_string() } else { format!("={f}") })) {
                td.set_text_content(Some(&f));
            }
        }
        if self.active_cell.get() != Some((r, c)) {
            self.active_cell.set(Some((r, c)));
            self.sel_range.set(Some(((r, c), (r, c))));
            self.repaint_selection();
        }
        self.update_formula_bar();
    }

    fn on_focusout(&self, e: &Event) {
        let Some((td, r, c)) = cell_of(e) else { return };
        let text = td.text_content().unwrap_or_default();
        if !self.commit_cell(r, c, &text) {
            // Unchanged: show the value again instead of the formula.
            let si = self.active.get();
            let edited = self.edits.borrow().get(&si).is_some_and(|m| m.contains_key(&(r, c)));
            if !edited {
                let v = self.with_cell(si, r, c, |cell| (cell_formula(cell).is_some() && !cell.value.is_empty()).then(|| cell.value.clone()));
                if let Some(Some(v)) = v {
                    td.set_text_content(Some(&v));
                }
            }
            return;
        }
        self.set_td(&td, r, c);
        if self.active_cell.get() == Some((r, c)) {
            self.update_formula_bar();
        }
    }

    fn on_keydown(self: &Rc<Self>, e: &Event) {
        let Some((td, r, c)) = cell_of(e) else { return };
        let Some(k) = e.dyn_ref::<KeyboardEvent>() else { return };
        let key = k.key();
        if key == "Enter" || key == "Tab" {
            e.prevent_default();
            let shift = k.shift_key();
            let d = if shift { -1 } else { 1 };
            let nr = if key == "Enter" { r as isize + d } else { r as isize };
            let nc = if key == "Tab" { c as isize + d } else { c as isize };
            self.focus_cell(nr, nc);
        } else if key == "Escape" {
            let _ = td.blur();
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
    fn draft(&self) -> Option<DraftContent> {
        let mut cells = self.edited_cells();
        let in_cell = self.focused_draft();
        let in_bar = || {
            let focused = self.doc.active_element().is_some_and(|e| e.is_same_node(Some(self.formula_input.unchecked_ref())));
            let (r, c) = self.active_cell.get().filter(|_| focused)?;
            Some((r, c, self.formula_input.value()))
        };
        if let Some((r, c, val)) = in_cell.or_else(in_bar).filter(|_| self.writable) {
            let si = self.active.get();
            if val != self.cell_display(si, r, c).raw_edit {
                cells.retain(|x| (x.0, x.1, x.2) != (si, r, c));
                cells.push((si, r, c, val));
            }
        }
        (!cells.is_empty()).then(|| DraftContent::Sheet { edits: self.as_edits(&cells) })
    }

    /// The file as it is on disk now, with the unsaved cells, as a new file.
    async fn save_copy(self: Rc<Self>, to: String) -> Result<(), String> {
        let edits = self.as_edits(&self.edited_cells());
        let path = self.path.borrow().clone();
        let args = WriteArgs { root: self.root, path: &path, edits: &edits, expected: "", copy_to: Some(&to) };
        invoke::<_, String>("write_sheet", &args).await.map(|_| ())
    }

    async fn save(self: Rc<Self>) -> Result<bool, String> {
        if !self.writable {
            return Ok(false);
        }
        if let Some(a) = self.doc.active_element().and_then(|e| e.dyn_into::<HtmlElement>().ok()) {
            let _ = a.blur();
        }
        let turn = self.disk.turn().await;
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
        self.disk.save(&path, args).await?;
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
        };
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

/// Wire up one open workbook: build `Sh`, listeners, first render, and the viewer API.
fn setup(ctx: &ViewerCtx, wrap: &HtmlElement, info: BookInfo, path: String) -> Rc<Sh> {
    let writable = info.writable;
    let version = info.version.clone();
    let format = if info.format.is_empty() { ext_of(&path) } else { info.format.clone() }.to_uppercase();
    let can_edit_cell = ctx.edit && writable;
    let sheets: Vec<SheetMeta> = if info.sheets.is_empty() {
        vec![SheetMeta { name: "Sheet1".into(), rows: 0, cols: 0 }]
    } else {
        info.sheets.into_iter().map(|s| SheetMeta { name: s.name, rows: s.total_rows, cols: s.total_cols }).collect()
    };

    let badge = if can_edit_cell {
        r#"<span class="note-badge edit">Editing</span><span class="muted">Click a cell to change it. Ctrl+S saves.</span>"#.to_string()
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
    let formula_input: HtmlInputElement = q(".sheet-formula-input").unchecked_into();
    formula_input.set_read_only(!can_edit_cell);
    formula_input.set_placeholder(if can_edit_cell { "Enter value or =formula (Enter to commit)" } else { "Read-only cell value / formula" });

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
        latex_btn: latex_btn.clone(),
        path: RefCell::new(path),
        disk: Disk::new(ctx.root, version, false),
        sheets: RefCell::new(sheets),
        edits: RefCell::new(HashMap::new()),
        tiles: RefCell::new(Tiles::default()),
        destroyed: Cell::new(false),
        active: Cell::new(0),
        active_cell: Cell::new(Some((0, 0))),
        sel_range: Cell::new(Some(((0, 0), (0, 0)))),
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
                        let copied = if let Some(win) = web_sys::window() {
                            let nav = win.navigator();
                            if let Ok(cb) = js_sys::Reflect::get(&nav, &JsValue::from_str("clipboard")) {
                                if let Ok(f) = js_sys::Reflect::get(&cb, &JsValue::from_str("writeText")) {
                                    if let Ok(func) = f.dyn_into::<js_sys::Function>() {
                                        let _ = func.call1(&cb, &JsValue::from_str(&tex));
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if copied {
                            toast(format!("Copied {sheet_name}!{range} as LaTeX booktabs table"), "info");
                        } else {
                            toast("Generated LaTeX table (clipboard unavailable)", "info");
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
                s.render(false);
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
    // Cell selection click (supports Shift+Click for range selection in both read-only & edit modes).
    {
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "click", false, move |e| {
            let Some(s) = wk.upgrade() else { return };
            let Some((_, r, c)) = cell_of(&e) else { return };
            let extend = e.dyn_ref::<MouseEvent>().is_some_and(|me| me.shift_key());
            s.select_cell(r, c, extend);
        });
    }
    // Formula bar input: Enter commits, Escape cancels.
    if can_edit_cell {
        let wk = w(&weak);
        sh.listen(sh.formula_input.unchecked_ref(), "keydown", false, move |e| {
            let Some(s) = wk.upgrade() else { return };
            let Some(k) = e.dyn_ref::<KeyboardEvent>() else { return };
            let Some((r, c)) = s.active_cell.get() else { return };
            match k.key().as_str() {
                "Enter" => {
                    e.prevent_default();
                    let val = s.formula_input.value();
                    if s.commit_cell(r, c, &val) {
                        if let Some(td) = s.td_index.borrow().get(&(r, c)).cloned() {
                            s.set_td(&td, r, c);
                        }
                    }
                    let _ = s.formula_input.blur();
                    s.focus_cell(r as isize + if k.shift_key() { -1 } else { 1 }, c as isize);
                }
                "Escape" => {
                    e.prevent_default();
                    let d = s.cell_display(s.active.get(), r, c);
                    s.formula_input.set_value(&d.raw_edit);
                    let _ = s.formula_input.blur();
                }
                _ => {}
            }
        });
    }
    // Cell editing.
    if can_edit_cell {
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "focusin", false, move |e| {
            if let Some(s) = wk.upgrade() {
                s.on_focusin(&e);
            }
        });
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "input", false, move |e| {
            let Some(s) = wk.upgrade() else { return };
            if let Some((td, r, c)) = cell_of(&e) {
                if s.active_cell.get() == Some((r, c)) {
                    s.formula_input.set_value(&td.text_content().unwrap_or_default());
                }
            }
        });
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "focusout", false, move |e| {
            if let Some(s) = wk.upgrade() {
                s.on_focusout(&e);
            }
        });
        let wk = w(&weak);
        sh.listen(sh.scroll.unchecked_ref(), "keydown", false, move |e| {
            if let Some(s) = wk.upgrade() {
                s.on_keydown(&e);
            }
        });
    }

    sh.render(true);
    sh.calibrate();
    sh.draw_tabs();
    sh.update_formula_bar();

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
            draft: Some(Rc::new(move || draft_sh.draft())),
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
