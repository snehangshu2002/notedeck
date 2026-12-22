//! Zero-dependency HTML5 `<canvas>` force-directed graph of linked files.
//!
//! The layout runs until it settles and then nothing is drawn any more: every change (pointer,
//! filter, theme, size, data) asks for a frame with `Engine::wake`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::rc::{Rc, Weak};

use leptos::html;
use leptos::prelude::*;
use notedeck_types::GraphData;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement};

use crate::state::{use_store, Hist, Store};
use crate::tauri::get_graph_data;
use crate::util::{base_name, icon_view, parent_path, request_frame, spawn};

/// The layout stops moving below this energy.
const SETTLED: f64 = 0.005;
const COOLING: f64 = 0.9772;
const LINK_LEN: f64 = 60.0;
const CHARGE: f64 = 260.0;
const MAX_ZOOM: f64 = 6.0;
/// Pointer travel (px) that turns a click into a drag.
const DRAG_START: f64 = 4.0;
const LABEL_CHARS: usize = 28;
const LABEL_H: f64 = 14.0;
const LABEL_FONT: f64 = 12.0;

type Rect = [f64; 4]; // left, top, right, bottom

#[derive(Clone, Default)]
struct SimNode {
    path: String,
    /// Title, with what tells it apart from equal titles.
    label: String,
    /// `label`, shortened for the canvas.
    short: String,
    ext: String,
    tag_count: usize,
    degree: usize,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    radius: f64,
    /// Width of `short` on the canvas; negative until measured.
    text_w: f64,
    /// Side the label was last drawn on, kept while there is room so labels do not jump.
    side: usize,
}

#[derive(Clone, Debug)]
struct Tooltip {
    /// Shown in the right corner because the file is under the left one.
    right: bool,
    label: String,
    path: String,
    degree: usize,
    tag_count: usize,
    last: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    x: f64,
    y: f64,
    zoom: f64,
}

/// Colours and font of the page, read again after a theme change.
#[derive(Default)]
struct Look {
    bg: String,
    fg: String,
    muted: String,
    accent: String,
    font: String,
    dark: bool,
}

enum Drag {
    Pan,
    Node(usize),
}

struct GraphState {
    data: GraphData,
    all_nodes: Vec<SimNode>,
    all_edges: Vec<(usize, usize)>,
    /// Energy left in the layout of all files while only a part is shown.
    all_alpha: f64,
    /// What is shown: everything, or the neighbourhood of the last file.
    nodes: Vec<SimNode>,
    edges: Vec<(usize, usize)>,
    adj: Vec<Vec<usize>>,
    /// Indices of `nodes`, most linked first.
    by_degree: Vec<usize>,
    local: bool,
    last: Option<String>,
    cam: Camera,
    /// Keep everything in view until the user moves the view.
    auto_fit: bool,
    hovered: Option<usize>,
    drag: Option<Drag>,
    drag_moved: bool,
    down: (f64, f64),
    pointer: (f64, f64),
    filter: String,
    alpha: f64,
    look: Option<Look>,
    label_hits: Vec<(usize, Rect)>,
    width: f64,
    height: f64,
    dpr: f64,
}

impl Default for GraphState {
    fn default() -> Self {
        Self {
            data: GraphData::default(),
            all_nodes: Vec::new(),
            all_edges: Vec::new(),
            all_alpha: 1.0,
            nodes: Vec::new(),
            edges: Vec::new(),
            adj: Vec::new(),
            by_degree: Vec::new(),
            local: false,
            last: None,
            cam: Camera { x: 0.0, y: 0.0, zoom: 1.0 },
            auto_fit: true,
            hovered: None,
            drag: None,
            drag_moved: false,
            down: (0.0, 0.0),
            pointer: (0.0, 0.0),
            filter: String::new(),
            alpha: 0.0,
            look: None,
            label_hits: Vec::new(),
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
        }
    }
}

// ---------------------------------------------------------------- data

/// Legend name and colour (dark, light) of a file type.
fn type_look(ext: &str) -> (&'static str, &'static str, &'static str) {
    match ext {
        "md" | "markdown" => ("Notes", "#60a5fa", "#2563eb"),
        "pdf" => ("PDF", "#f87171", "#dc2626"),
        "tex" | "latex" => ("LaTeX", "#4ade80", "#16a34a"),
        "xlsx" | "xlsm" | "ods" | "csv" => ("Tables", "#fbbf24", "#d97706"),
        "html" | "htm" => ("HTML", "#fb923c", "#ea580c"),
        "docx" | "pptx" | "odt" | "odp" => ("Office", "#a78bfa", "#7c3aed"),
        _ => ("Other", "#94a3b8", "#64748b"),
    }
}

/// Cut in the middle: names in a series ("Draft 12") often differ only at the end.
fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let tail = max / 4;
    let head: String = s.chars().take(max - tail - 1).collect();
    let end: String = s.chars().skip(s.chars().count() - tail).collect();
    format!("{}\u{2026}{}", head.trim_end(), end.trim_start())
}

/// Titles carry no extension; equal ones get it back, or their folder if that does not help.
/// Returns (full, shortened) names.
fn display_names(files: &[(&str, &str, &str)]) -> Vec<(String, String)> {
    let mut same: HashMap<&str, Vec<&str>> = HashMap::new();
    for (label, ext, _) in files {
        same.entry(label).or_default().push(ext);
    }
    files
        .iter()
        .map(|(label, ext, path)| {
            let twins = &same[label];
            let hint = if twins.len() < 2 {
                String::new()
            } else if twins.iter().filter(|e| *e == ext).count() == 1 {
                format!(" .{ext}")
            } else {
                let parent = base_name(parent_path(path));
                format!(" \u{b7} {}", if parent.is_empty() { base_name(path) } else { parent })
            };
            let hint_short = shorten(&hint, LABEL_CHARS / 2);
            let room = LABEL_CHARS - hint_short.chars().count();
            (format!("{label}{hint}"), format!("{}{hint_short}", shorten(label, room)))
        })
        .collect()
}

/// Nodes and links for the layout. Two files that link to each other in several ways count as
/// one link. Files that were there before keep their place.
fn build_sim(data: &GraphData, before: &[SimNode]) -> (Vec<SimNode>, Vec<(usize, usize)>) {
    let n = data.nodes.len();
    let old: HashMap<&str, &SimNode> = before.iter().map(|p| (p.path.as_str(), p)).collect();
    let index: HashMap<&str, usize> = data.nodes.iter().enumerate().map(|(i, g)| (g.id.as_str(), i)).collect();
    let mut edges: Vec<(usize, usize)> = data
        .edges
        .iter()
        .filter_map(|e| Some((*index.get(e.source.as_str())?, *index.get(e.target.as_str())?)))
        .filter(|(a, b)| a != b)
        .map(|(a, b)| (a.min(b), a.max(b)))
        .collect();
    edges.sort_unstable();
    edges.dedup();
    let mut degree = vec![0usize; n];
    for &(a, b) in &edges {
        degree[a] += 1;
        degree[b] += 1;
    }
    let exts: Vec<String> = data.nodes.iter().map(|g| g.ext.to_ascii_lowercase()).collect();
    let files: Vec<_> = data.nodes.iter().zip(&exts).map(|(g, e)| (g.label.as_str(), e.as_str(), g.path.as_str())).collect();
    let names = display_names(&files);
    let nodes = names
        .into_iter()
        .enumerate()
        .map(|(i, (label, short))| {
            let g = &data.nodes[i];
            let angle = i as f64 * 2.399_963_229_728_653; // golden angle
            let r = LINK_LEN * 0.6 * (i as f64 + 0.5).sqrt();
            let (x, y) = old.get(g.path.as_str()).map_or((r * angle.cos(), r * angle.sin()), |o| (o.x, o.y));
            SimNode {
                path: g.path.clone(),
                label,
                short,
                ext: exts[i].clone(),
                tag_count: g.tag_count,
                degree: degree[i],
                x,
                y,
                radius: (4.0 + (degree[i] as f64).sqrt() * 1.8).min(16.0),
                text_w: -1.0,
                ..Default::default()
            }
        })
        .collect();
    (nodes, edges)
}

/// Show all files, or those within two links of the last file.
fn rebuild_view(s: &mut GraphState) {
    s.hovered = None;
    s.drag = None;
    s.label_hits.clear();
    if !s.local {
        s.nodes = s.all_nodes.clone();
        s.edges = s.all_edges.clone();
        s.alpha = s.all_alpha;
    } else {
        let start = s.last.as_ref().and_then(|p| s.all_nodes.iter().position(|n| &n.path == p));
        let mut keep: HashSet<usize> = start.into_iter().collect();
        for _hop in 0..2 {
            let near: Vec<usize> = s
                .all_edges
                .iter()
                .filter(|(a, b)| keep.contains(a) != keep.contains(b))
                .flat_map(|&(a, b)| [a, b])
                .collect();
            keep.extend(near);
        }
        let mut keep: Vec<usize> = keep.into_iter().collect();
        keep.sort_unstable();
        let remap: HashMap<usize, usize> = keep.iter().enumerate().map(|(new, &old)| (old, new)).collect();
        s.nodes = keep.iter().map(|&i| s.all_nodes[i].clone()).collect();
        s.edges = s.all_edges.iter().filter_map(|(a, b)| Some((*remap.get(a)?, *remap.get(b)?))).collect();
        s.alpha = 1.0;
    }
    s.adj = vec![Vec::new(); s.nodes.len()];
    for &(a, b) in &s.edges {
        s.adj[a].push(b);
        s.adj[b].push(a);
    }
    s.by_degree = (0..s.nodes.len()).collect();
    let nodes = &s.nodes;
    s.by_degree.sort_by_key(|&i| std::cmp::Reverse(nodes[i].degree));
}

fn matches_filter(node: &SimNode, filter: &str) -> bool {
    node.label.to_lowercase().contains(filter) || node.path.to_lowercase().contains(filter)
}

// ---------------------------------------------------------------- layout

/// One step of the layout. Far files push as groups (one level of cells), so it stays quick
/// with thousands of files.
fn step_physics(s: &mut GraphState) {
    let held = match s.drag {
        Some(Drag::Node(i)) if s.drag_moved => Some(i),
        _ => None,
    };
    let (nodes, alpha) = (&mut s.nodes, s.alpha);
    let n = nodes.len();
    let (l, t, r, b) = bounds(nodes.iter());
    let side = ((n as f64 / 10.0).sqrt().ceil() as usize).clamp(1, 40);
    let side = if n <= 400 { 1 } else { side };
    let size = ((r - l).max(b - t) / side as f64).max(1.0);
    let cell = |v: f64, from: f64| (((v - from) / size) as usize).min(side - 1);
    let mut cells: Vec<(Vec<usize>, f64, f64)> = vec![(Vec::new(), 0.0, 0.0); side * side];
    for (i, p) in nodes.iter().enumerate() {
        let c = &mut cells[cell(p.y, t) * side + cell(p.x, l)];
        c.0.push(i);
        c.1 += p.x;
        c.2 += p.y;
    }
    for i in 0..n {
        let (x, y) = (nodes[i].x, nodes[i].y);
        let (cx, cy) = (cell(x, l), cell(y, t));
        let (mut fx, mut fy) = (0.0, 0.0);
        let mut push = |ox: f64, oy: f64, count: f64| {
            let (dx, dy) = (x - ox, y - oy);
            let f = CHARGE * count / (dx * dx + dy * dy).max(30.0);
            fx += dx * f;
            fy += dy * f;
        };
        for (k, (members, sx, sy)) in cells.iter().enumerate() {
            if members.is_empty() {
                continue;
            }
            if (k % side).abs_diff(cx) <= 1 && (k / side).abs_diff(cy) <= 1 {
                members.iter().filter(|&&j| j != i).for_each(|&j| push(nodes[j].x, nodes[j].y, 1.0));
            } else {
                let count = members.len() as f64;
                push(sx / count, sy / count, count);
            }
        }
        nodes[i].vx += fx * alpha;
        nodes[i].vy += fy * alpha;
    }
    for &(a, b) in &s.edges {
        let (da, db) = (nodes[a].degree.max(1) as f64, nodes[b].degree.max(1) as f64);
        let (dx, dy) = (nodes[b].x - nodes[a].x, nodes[b].y - nodes[a].y);
        let d = (dx * dx + dy * dy).sqrt().max(1.0);
        let f = (d - LINK_LEN) / d * alpha / da.min(db);
        let bias = da / (da + db); // the one with fewer links moves more
        nodes[b].vx -= dx * f * bias;
        nodes[b].vy -= dy * f * bias;
        nodes[a].vx += dx * f * (1.0 - bias);
        nodes[a].vy += dy * f * (1.0 - bias);
    }
    for (i, p) in nodes.iter_mut().enumerate() {
        if held == Some(i) {
            (p.vx, p.vy) = (0.0, 0.0);
            continue;
        }
        p.vx = (p.vx - p.x * 0.07 * alpha) * 0.6;
        p.vy = (p.vy - p.y * 0.07 * alpha) * 0.6;
        p.x += p.vx;
        p.y += p.vy;
    }
    s.alpha *= COOLING;
}

fn moving(s: &GraphState) -> bool {
    s.alpha >= SETTLED && !s.nodes.is_empty()
}

/// Run the layout for at most `ms` milliseconds and `steps` steps.
fn run_layout(s: &mut GraphState, ms: f64, steps: usize) {
    let until = js_sys::Date::now() + ms;
    for _ in 0..steps {
        if !moving(s) {
            break;
        }
        step_physics(s);
        if js_sys::Date::now() >= until {
            break;
        }
    }
}

// ---------------------------------------------------------------- view

fn bounds<'a>(nodes: impl IntoIterator<Item = &'a SimNode>) -> (f64, f64, f64, f64) {
    nodes
        .into_iter()
        .map(|n| (n.x, n.y))
        .fold(None, |b: Option<(f64, f64, f64, f64)>, (x, y)| {
            let (l, t, r, bo) = b.unwrap_or((x, y, x, y));
            Some((l.min(x), t.min(y), r.max(x), bo.max(y)))
        })
        .unwrap_or((0.0, 0.0, 0.0, 0.0))
}

/// The camera that shows the box, with room for labels and the controls at the bottom.
fn fit_camera((l, t, r, b): (f64, f64, f64, f64), w: f64, h: f64) -> Camera {
    let side = (w * 0.12).min(70.0);
    let (top, bottom) = ((h * 0.08).min(30.0), (h * 0.14).min(64.0));
    let zoom = ((w - 2.0 * side) / (r - l).max(1.0)).min((h - top - bottom) / (b - t).max(1.0)).clamp(0.02, 1.8);
    Camera {
        x: w * 0.5 - (l + r) * 0.5 * zoom,
        y: top + (h - top - bottom) * 0.5 - (t + b) * 0.5 * zoom,
        zoom,
    }
}

fn zoom_at(cam: Camera, sx: f64, sy: f64, factor: f64, min: f64) -> Camera {
    let zoom = (cam.zoom * factor).clamp(min, MAX_ZOOM);
    let k = zoom / cam.zoom;
    Camera { x: sx - (sx - cam.x) * k, y: sy - (sy - cam.y) * k, zoom }
}

impl GraphState {
    fn screen(&self, i: usize) -> (f64, f64) {
        let n = &self.nodes[i];
        (n.x * self.cam.zoom + self.cam.x, n.y * self.cam.zoom + self.cam.y)
    }

    /// Dots grow slower than distances, so zooming in makes room.
    fn dot(&self, i: usize) -> f64 {
        self.nodes[i].radius * self.cam.zoom.sqrt().clamp(0.55, 1.6)
    }

    fn fit(&mut self) {
        self.cam = fit_camera(bounds(&self.nodes), self.width, self.height);
        self.auto_fit = true;
    }

    fn zoom_by(&mut self, sx: f64, sy: f64, factor: f64) {
        let min = fit_camera(bounds(&self.nodes), self.width, self.height).zoom.min(1.0) * 0.5;
        self.cam = zoom_at(self.cam, sx, sy, factor, min);
        self.auto_fit = false;
    }

    fn pan(&mut self, dx: f64, dy: f64) {
        self.cam.x += dx;
        self.cam.y += dy;
        self.auto_fit = false;
    }

    /// The file under the pointer: its dot, or its label.
    fn hit(&self, sx: f64, sy: f64) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for i in 0..self.nodes.len() {
            let (x, y) = self.screen(i);
            let d = (x - sx).hypot(y - sy);
            if d <= self.dot(i) + 4.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i).or_else(|| {
            self.label_hits.iter().find(|(_, r)| sx >= r[0] && sx <= r[2] && sy >= r[1] && sy <= r[3]).map(|(i, _)| *i)
        })
    }

    fn matches(&self) -> Vec<usize> {
        (0..self.nodes.len()).filter(|&i| matches_filter(&self.nodes[i], &self.filter)).collect()
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Box of a label on one side of a dot: below, above, right, left.
fn label_rect(side: usize, x: f64, y: f64, r: f64, w: f64) -> Rect {
    let (left, top) = match side {
        0 => (x - w * 0.5, y + r + 3.0),
        1 => (x - w * 0.5, y - r - 3.0 - LABEL_H),
        2 => (x + r + 5.0, y - LABEL_H * 0.5),
        _ => (x - r - 5.0 - w, y - LABEL_H * 0.5),
    };
    [left, top, left + w, top + LABEL_H]
}

/// First side with room, starting with the one used before.
fn place(prefer: usize, rect: impl Fn(usize) -> Rect, free: impl Fn(&Rect) -> bool) -> Option<(usize, Rect)> {
    std::iter::once(prefer).chain((0..4).filter(|s| *s != prefer)).map(|s| (s, rect(s))).find(|(_, r)| free(r))
}

fn text_width(ctx: &CanvasRenderingContext2d, text: &str) -> f64 {
    ctx.measure_text(text).map_or(text.chars().count() as f64 * 6.5, |m| m.width())
}

fn draw(ctx: &CanvasRenderingContext2d, s: &mut GraphState) {
    let look = s.look.take().unwrap_or_default();
    let (w, h) = (s.width, s.height);
    let _ = ctx.set_transform(s.dpr, 0.0, 0.0, s.dpr, 0.0, 0.0);
    ctx.set_global_alpha(1.0);
    ctx.set_fill_style_str(&look.bg);
    ctx.fill_rect(0.0, 0.0, w, h);

    let n = s.nodes.len();
    let last = s.last.as_ref().and_then(|p| s.nodes.iter().position(|x| &x.path == p));
    let filtering = !s.filter.is_empty();
    let hit: Vec<bool> = if filtering { s.nodes.iter().map(|x| matches_filter(x, &s.filter)).collect() } else { vec![true; n] };
    let mut near = vec![s.hovered.is_none(); n];
    if let Some(hov) = s.hovered {
        near[hov] = true;
        s.adj[hov].iter().for_each(|&i| near[i] = true);
    }
    // Hovering wins over the filter, so the links of any file can be read.
    let lit = |i: usize| near[i] && (hit[i] || s.hovered.is_some());
    let pos: Vec<(f64, f64)> = (0..n).map(|i| s.screen(i)).collect();
    let dots: Vec<f64> = (0..n).map(|i| s.dot(i)).collect();

    // Links: the quiet ones in one go, then those of the hovered file.
    let quiet = if s.hovered.is_some() || filtering { 0.07 } else { 0.18 };
    let is_hot = |a: usize, b: usize| match s.hovered {
        Some(x) => a == x || b == x,
        None => filtering && hit[a] && hit[b],
    };
    ctx.set_stroke_style_str(&look.fg);
    for hot in [false, true] {
        ctx.set_global_alpha(if hot { 0.55 } else { quiet });
        ctx.set_line_width(if hot { 1.4 } else { 1.0 });
        ctx.begin_path();
        for &(a, b) in s.edges.iter().filter(|(a, b)| is_hot(*a, *b) == hot) {
            ctx.move_to(pos[a].0, pos[a].1);
            ctx.line_to(pos[b].0, pos[b].1);
        }
        ctx.stroke();
    }

    for i in 0..n {
        let ((x, y), r) = (pos[i], dots[i]);
        if x < -30.0 || y < -30.0 || x > w + 30.0 || y > h + 30.0 {
            continue;
        }
        let (_, dark, light) = type_look(&s.nodes[i].ext);
        // A rim in the background colour keeps touching dots apart and links from showing through.
        ctx.set_global_alpha(1.0);
        ctx.set_fill_style_str(&look.bg);
        ctx.begin_path();
        let _ = ctx.arc(x, y, r + 1.5, 0.0, 2.0 * PI);
        ctx.fill();
        ctx.set_global_alpha(if lit(i) { 1.0 } else { 0.2 });
        ctx.set_fill_style_str(if look.dark { dark } else { light });
        ctx.begin_path();
        let _ = ctx.arc(x, y, r, 0.0, 2.0 * PI);
        ctx.fill();
        if s.hovered == Some(i) || last == Some(i) {
            ctx.set_global_alpha(1.0);
            ctx.set_stroke_style_str(if s.hovered == Some(i) { &look.fg } else { &look.accent });
            ctx.set_line_width(2.0);
            ctx.begin_path();
            let _ = ctx.arc(x, y, r + 3.5, 0.0, 2.0 * PI);
            ctx.stroke();
        }
    }

    // Labels: the hovered file, the last one, neighbours or matches, then the most linked.
    let normal = format!("{LABEL_FONT}px {}", look.font);
    let bold = format!("600 {LABEL_FONT}px {}", look.font);
    ctx.set_text_align("left");
    ctx.set_text_baseline("middle");
    ctx.set_line_join("round");
    ctx.set_line_width(3.0);
    ctx.set_stroke_style_str(&look.bg);
    let wanted = |i: usize| (s.hovered.is_some() && near[i]) || (s.hovered.is_none() && filtering && hit[i]);
    // The most linked files are named even if that covers a dot or two.
    let room = ((w * h / 8000.0) as usize).clamp(12, 220);
    let mut hub = vec![false; n];
    s.by_degree.iter().take((room / 5).min(12)).filter(|&&i| s.nodes[i].degree >= 4 && s.hovered.is_none() && hit[i]).for_each(|&i| hub[i] = true);
    let mut order: Vec<usize> = s.hovered.into_iter().chain(last).collect();
    order.extend(s.by_degree.iter().copied().filter(|&i| wanted(i)));
    order.extend(s.by_degree.iter().copied().filter(|&i| !wanted(i) && (!filtering || hit[i])));
    let mut seen = vec![false; n];
    order.retain(|&i| {
        let (x, y) = pos[i];
        x > -40.0 && y > -20.0 && x < w + 40.0 && y < h + 20.0 && !std::mem::replace(&mut seen[i], true)
    });
    let mut placed: Vec<(usize, Rect)> = Vec::new();
    for i in order.into_iter().take(room * 5) {
        if placed.len() >= room {
            break;
        }
        let strong = s.hovered == Some(i) || last == Some(i);
        let text = if s.hovered == Some(i) { shorten(&s.nodes[i].label, 60) } else { s.nodes[i].short.clone() };
        ctx.set_font(if strong { &bold } else { &normal });
        let tw = if strong {
            text_width(ctx, &text)
        } else {
            if s.nodes[i].text_w < 0.0 {
                s.nodes[i].text_w = text_width(ctx, &text);
            }
            s.nodes[i].text_w
        };
        let ((x, y), r) = (pos[i], dots[i]);
        let ring = if strong { 4.0 } else { 0.0 };
        let rect = |side| label_rect(side, x, y, r + ring, tw);
        let apart = |q: &Rect| {
            let grown = [q[0] - 5.0, q[1] - 2.0, q[2] + 5.0, q[3] + 2.0];
            q[0] >= 2.0 && q[1] >= 2.0 && q[2] <= w - 2.0 && q[3] <= h - 2.0 && !placed.iter().any(|(_, p)| overlaps(&grown, p))
        };
        let clear = |q: &Rect| {
            apart(q)
                && (0..n).all(|j| {
                    let ((dx, dy), dr) = (pos[j], dots[j]);
                    j == i || !overlaps(q, &[dx - dr, dy - dr, dx + dr, dy + dr])
                })
        };
        let off_hubs = |q: &Rect| {
            let grown = |j: usize| [pos[j].0 - dots[j], pos[j].1 - dots[j], pos[j].0 + dots[j], pos[j].1 + dots[j]];
            apart(q) && (0..n).all(|j| j == i || !(hub[j] || last == Some(j) || s.hovered == Some(j)) || !overlaps(q, &grown(j)))
        };
        let side = s.nodes[i].side;
        let spot = place(side, rect, clear)
            .or_else(|| (strong || hub[i] || wanted(i)).then(|| place(side, rect, off_hubs)).flatten())
            .or_else(|| strong.then(|| place(side, rect, apart)).flatten())
            .or_else(|| (s.hovered == Some(i)).then(|| (side, rect(side))));
        let Some((side, q)) = spot else { continue };
        s.nodes[i].side = side;
        placed.push((i, q));
        ctx.set_global_alpha(if lit(i) || last == Some(i) { 1.0 } else { 0.25 });
        ctx.set_fill_style_str(match () {
            _ if s.hovered == Some(i) => &look.fg,
            _ if last == Some(i) => &look.accent,
            _ if wanted(i) || hub[i] => &look.fg,
            _ => &look.muted,
        });
        let _ = ctx.stroke_text(&text, q[0], (q[1] + q[3]) * 0.5);
        let _ = ctx.fill_text(&text, q[0], (q[1] + q[3]) * 0.5);
    }
    ctx.set_global_alpha(1.0);
    s.label_hits = placed;
    s.look = Some(look);
}

// ---------------------------------------------------------------- engine

/// The state with its canvas; asks the browser for a frame only when something changed.
struct Engine {
    st: RefCell<GraphState>,
    canvas: RefCell<Option<HtmlCanvasElement>>,
    on_frame: RefCell<Option<Closure<dyn FnMut()>>>,
    pending: Cell<Option<i32>>,
    destroyed: Cell<bool>,
}

impl Engine {
    fn new() -> Rc<Self> {
        let me = Rc::new(Self {
            st: RefCell::default(),
            canvas: RefCell::new(None),
            on_frame: RefCell::new(None),
            pending: Cell::new(None),
            destroyed: Cell::new(false),
        });
        let weak: Weak<Self> = Rc::downgrade(&me);
        *me.on_frame.borrow_mut() = Some(Closure::new(move || {
            if let Some(e) = weak.upgrade() {
                e.pending.set(None);
                e.frame();
            }
        }));
        me
    }

    fn wake(&self) {
        if self.destroyed.get() || self.pending.get().is_some() || self.canvas.borrow().is_none() {
            return;
        }
        let cb = self.on_frame.borrow();
        if let (Some(win), Some(cb)) = (web_sys::window(), cb.as_ref()) {
            self.pending.set(win.request_animation_frame(cb.as_ref().unchecked_ref()).ok());
        }
    }

    fn frame(&self) {
        let canvas = self.canvas.borrow();
        let Some(canvas) = canvas.as_ref().filter(|_| !self.destroyed.get()) else { return };
        let mut s = self.st.borrow_mut();
        if s.look.is_none() {
            s.look = Some(read_look(canvas));
            s.nodes.iter_mut().for_each(|n| n.text_w = -1.0);
        }
        let was_moving = moving(&s);
        run_layout(&mut s, 8.0, 5);
        if s.auto_fit && was_moving {
            s.fit();
        }
        if let Ok(Some(ctx)) = canvas.get_context("2d") {
            draw(&ctx.unchecked_into(), &mut s);
        }
        let again = moving(&s);
        drop(s);
        if again {
            self.wake();
        }
    }

    /// Match the canvas to its size on screen, in device pixels, and draw at once: setting the
    /// size cleared it.
    fn resize(&self) {
        {
            let canvas = self.canvas.borrow();
            let Some(canvas) = canvas.as_ref() else { return };
            let rect = canvas.get_bounding_client_rect();
            let mut s = self.st.borrow_mut();
            (s.width, s.height) = (rect.width().max(1.0), rect.height().max(1.0));
            s.dpr = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
            canvas.set_width((s.width * s.dpr).round() as u32);
            canvas.set_height((s.height * s.dpr).round() as u32);
            if s.auto_fit {
                s.fit();
            }
        }
        self.frame();
    }

    /// Lay out what is shown now, mostly before it is first seen, and fit it.
    fn settle_and_fit(&self) {
        let calm = web_sys::window()
            .and_then(|w| w.match_media("(prefers-reduced-motion: reduce)").ok().flatten())
            .is_some_and(|m| m.matches());
        {
            let mut s = self.st.borrow_mut();
            run_layout(&mut s, if calm { 1500.0 } else { 120.0 }, usize::MAX);
            s.fit();
        }
        self.wake();
    }

    fn set_local(&self, local: bool) {
        {
            let mut s = self.st.borrow_mut();
            if s.local == local {
                return;
            }
            if !s.local {
                s.all_nodes = s.nodes.clone();
                s.all_alpha = s.alpha;
            }
            s.local = local;
            rebuild_view(&mut s);
        }
        self.settle_and_fit();
    }

    fn change(&self, f: impl FnOnce(&mut GraphState)) {
        f(&mut self.st.borrow_mut());
        self.wake();
    }

    fn stop(&self) {
        self.destroyed.set(true);
        if let (Some(id), Some(win)) = (self.pending.take(), web_sys::window()) {
            let _ = win.cancel_animation_frame(id);
        }
        self.canvas.borrow_mut().take();
    }
}

fn read_look(canvas: &HtmlCanvasElement) -> Look {
    let win = web_sys::window();
    let style = win.and_then(|w| w.get_computed_style(canvas).ok().flatten());
    let var = |name: &str, or: &str| {
        let v = style.as_ref().and_then(|c| c.get_property_value(name).ok()).unwrap_or_default();
        if v.trim().is_empty() { or.to_string() } else { v.trim().to_string() }
    };
    let dark = crate::util::document().document_element().is_some_and(|e| crate::util::attr(&e, "data-theme") == "dark");
    Look {
        bg: var("--bg", if dark { "#111317" } else { "#ffffff" }),
        fg: var("--fg", if dark { "#ededed" } else { "#171717" }),
        muted: var("--fg-muted", "#808080"),
        accent: var("--accent", "#3b82f6"),
        font: var("font-family", "sans-serif"),
        dark,
    }
}

thread_local! {
    /// Called with the library id when its index was updated; set while the graph is open.
    static ON_INDEXED: RefCell<Option<Rc<dyn Fn(u32)>>> = const { RefCell::new(None) };
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

/// Backend listeners live as long as the app, so one is shared by every visit to the graph.
fn listen_for_index() {
    if LISTENING.replace(true) {
        return;
    }
    // The watcher indexes a changed file before it reports it; "index-done" is the full index.
    for event in ["library-changed", "index-done"] {
        spawn(async move {
            let _ = crate::tauri::listen(event, |p: JsValue| {
                let f = ON_INDEXED.with_borrow(|f| f.clone());
                if let (Some(f), Some(root)) = (f, p.as_f64()) {
                    f(root as u32);
                }
            })
            .await;
        });
    }
}

/// The file that was open before the graph (the graph itself is not in the history).
fn last_file(store: Store) -> Option<(u32, String)> {
    let end = store.hist_idx.get_untracked();
    store.history.with_untracked(|h| {
        h.iter().take(usize::try_from(end + 1).unwrap_or(0)).rev().find_map(|e| match e {
            Hist::Entry(t) if !t.is_dir => Some((t.root, t.path.clone())),
            _ => None,
        })
    })
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", crate::util::locale_num(n), if n == 1 { one } else { many })
}

// ---------------------------------------------------------------- component

#[derive(Clone, PartialEq)]
enum Notice {
    NoLibrary,
    NoLinks,
    LastUnlinked,
    Error(String),
}

#[component]
pub fn GraphView() -> impl IntoView {
    let store = use_store();
    let canvas_ref = NodeRef::<html::Canvas>::new();
    let engine = Engine::new();
    let eng = StoredValue::new_local(engine.clone());
    let filter = RwSignal::new(String::new());
    let local = RwSignal::new(false);
    let tooltip: RwSignal<Option<Tooltip>> = RwSignal::new(None);
    let over_file = RwSignal::new(false);
    let dragging = RwSignal::new(false);
    let loading = RwSignal::new(true);
    let counts = RwSignal::new((0usize, 0usize));
    let found = RwSignal::new(None::<usize>);
    let notice: RwSignal<Option<Notice>> = RwSignal::new(None);
    let legend: RwSignal<Vec<(&'static str, &'static str, &'static str)>> = RwSignal::new(Vec::new());
    let last_shown = RwSignal::new(false);

    let last = last_file(store);
    let first_root = store.config.with_untracked(|c| {
        let known = last.as_ref().map(|l| l.0).filter(|id| c.roots.iter().any(|r| r.id == *id));
        known.or_else(|| c.roots.first().map(|r| r.id))
    });
    let root_sig = RwSignal::new(first_root.unwrap_or(0));
    let last = StoredValue::new(last);
    let last_here = move || last.with_value(|l| l.as_ref().filter(|l| l.0 == root_sig.get()).map(|l| l.1.clone()));

    // What the texts around the canvas say about the files shown.
    let describe = move || {
        eng.with_value(|e| {
            let s = e.st.borrow();
            counts.set((s.nodes.len(), s.edges.len()));
            found.set((!s.filter.is_empty()).then(|| s.matches().len()));
            let mut types: Vec<_> = s.nodes.iter().map(|n| type_look(&n.ext)).collect();
            types.sort_unstable();
            types.dedup();
            types.sort_by_key(|t| t.0 == "Other");
            legend.set(if types.len() > 1 { types } else { Vec::new() });
            last_shown.set(s.last.as_ref().is_some_and(|p| s.nodes.iter().any(|n| &n.path == p)));
            notice.set(match () {
                _ if s.all_nodes.is_empty() => Some(Notice::NoLinks),
                _ if s.nodes.is_empty() => Some(Notice::LastUnlinked),
                _ => None,
            });
        });
        tooltip.set(None);
        over_file.set(false);
    };

    let load_seq = Rc::new(Cell::new(0u64));
    // `fresh`: another library, as opposed to new links in the one shown.
    let load: Rc<dyn Fn(u32, bool)> = Rc::new(move |root, fresh| {
        let seq = load_seq.get() + 1;
        load_seq.set(seq);
        if root == 0 {
            loading.set(false);
            notice.set(Some(Notice::NoLibrary));
            return;
        }
        if fresh {
            loading.set(true);
            notice.set(None);
        }
        let (load_seq, engine) = (load_seq.clone(), engine.clone());
        spawn(async move {
            let res = get_graph_data(root).await;
            if load_seq.get() != seq || engine.destroyed.get() {
                return;
            }
            loading.set(false);
            let data = match res {
                Ok(data) => data,
                Err(e) => {
                    engine.change(|s| *s = GraphState { width: s.width, height: s.height, dpr: s.dpr, ..Default::default() });
                    describe();
                    notice.set(Some(Notice::Error(e)));
                    return;
                }
            };
            let keep_view = {
                let mut s = engine.st.borrow_mut();
                if !fresh && s.data == data {
                    return;
                }
                if !s.local {
                    s.all_nodes = std::mem::take(&mut s.nodes);
                }
                let before = if fresh { Vec::new() } else { std::mem::take(&mut s.all_nodes) };
                (s.all_nodes, s.all_edges) = build_sim(&data, &before);
                s.data = data;
                s.all_alpha = if before.is_empty() { 1.0 } else { 0.4 };
                s.last = last.with_value(|l| l.as_ref().filter(|l| l.0 == root).map(|l| l.1.clone()));
                s.local = local.get_untracked();
                rebuild_view(&mut s);
                !before.is_empty() && !s.auto_fit
            };
            if keep_view { engine.wake() } else { engine.settle_and_fit() }
            describe();
        });
    });

    {
        let load = load.clone();
        Effect::new(move |_| {
            let root = root_sig.get();
            if last_here().is_none() {
                local.set(false);
            }
            load(root, true);
        });
    }
    listen_for_index();
    ON_INDEXED.set(Some(Rc::new(move |root| {
        if root == root_sig.get_untracked() {
            load(root, false);
        }
    })));

    Effect::new(move |_| {
        store.theme.track();
        store.preview_vars.track();
        // The page may still be applying the theme; its colours are read in the next frame.
        request_frame(move || {
            let _ = eng.try_with_value(|e| e.change(|s| s.look = None));
        });
    });
    Effect::new(move |_| {
        let f = filter.get().trim().to_lowercase();
        eng.with_value(|e| {
            e.change(|s| s.filter = f);
            let s = e.st.borrow();
            found.set((!s.filter.is_empty()).then(|| s.matches().len()));
        });
    });
    let show_local = move |on: bool| {
        local.set(on);
        eng.with_value(|e| e.set_local(on));
        describe();
    };

    type Observer = (web_sys::ResizeObserver, Closure<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>);
    let observer: StoredValue<Option<Observer>, LocalStorage> = StoredValue::new_local(None);
    canvas_ref.on_load(move |cv| {
        let canvas: HtmlCanvasElement = cv.unchecked_into();
        eng.with_value(|e| {
            *e.canvas.borrow_mut() = Some(canvas.clone());
            e.resize();
            let weak = Rc::downgrade(e);
            let cb = Closure::<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>::new(move |_, _| {
                if let Some(e) = weak.upgrade() {
                    e.resize();
                }
            });
            if let Ok(ro) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
                ro.observe(&canvas);
                observer.set_value(Some((ro, cb)));
            }
        });
    });
    on_cleanup(move || {
        ON_INDEXED.set(None);
        let _ = eng.try_with_value(|e| e.stop());
        let _ = observer.try_update_value(|o| {
            if let Some((ro, _cb)) = o.take() {
                ro.disconnect();
            }
        });
    });

    let open = move |path: String| {
        let root = root_sig.get_untracked();
        spawn(async move { store.open_entry(root, &path, None).await });
    };
    let at = move |x: i32, y: i32| {
        let rect = canvas_ref.get_untracked().map(|c| c.get_bounding_client_rect());
        rect.map_or((0.0, 0.0), |r| (x as f64 - r.left(), y as f64 - r.top()))
    };
    let zoom_step = move |factor: f64| {
        eng.with_value(|e| {
            e.change(|s| {
                let (x, y) = (s.width * 0.5, s.height * 0.5);
                s.zoom_by(x, y, factor);
            })
        });
        tooltip.set(None);
    };
    let fit = move || {
        eng.with_value(|e| e.change(|s| s.fit()));
        tooltip.set(None);
    };

    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        if let Some(cv) = canvas_ref.get_untracked() {
            let _ = cv.set_pointer_capture(ev.pointer_id());
        }
        let p = at(ev.client_x(), ev.client_y());
        eng.with_value(|e| {
            let mut s = e.st.borrow_mut();
            s.drag = Some(s.hit(p.0, p.1).map_or(Drag::Pan, Drag::Node));
            s.drag_moved = false;
            (s.down, s.pointer) = (p, p);
        });
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let p = at(ev.client_x(), ev.client_y());
        eng.with_value(|e| {
            let mut s = e.st.borrow_mut();
            if s.drag.is_some() {
                if !s.drag_moved && (p.0 - s.down.0).hypot(p.1 - s.down.1) < DRAG_START {
                    return;
                }
                if !s.drag_moved {
                    s.drag_moved = true;
                    dragging.set(true);
                    tooltip.set(None);
                }
                let (dx, dy) = (p.0 - s.pointer.0, p.1 - s.pointer.1);
                s.pointer = p;
                if let Some(Drag::Node(i)) = s.drag {
                    let zoom = s.cam.zoom;
                    s.nodes[i].x += dx / zoom;
                    s.nodes[i].y += dy / zoom;
                    s.alpha = s.alpha.max(0.25);
                    s.auto_fit = false;
                } else {
                    s.pan(dx, dy);
                }
                drop(s);
                e.wake();
                return;
            }
            let hit = s.hit(p.0, p.1);
            let changed = s.hovered != hit;
            s.hovered = hit;
            if changed {
                over_file.set(hit.is_some());
            }
            if changed {
                tooltip.set(hit.map(|i| {
                    let n = &s.nodes[i];
                    let (x, y) = s.screen(i);
                    let right = x < 340.0 && y < 130.0;
                    let last = s.last.as_ref() == Some(&n.path);
                    Tooltip { right, label: n.label.clone(), path: n.path.clone(), degree: n.degree, tag_count: n.tag_count, last }
                }));
            }
            drop(s);
            if changed {
                e.wake();
            }
        });
    };
    let end_drag = move |click: bool| {
        dragging.set(false);
        let path = eng.with_value(|e| {
            let mut s = e.st.borrow_mut();
            if s.drag_moved && matches!(s.drag, Some(Drag::Node(_))) {
                // The file stays where it was dropped; the others only finish making room.
                s.alpha = s.alpha.min(0.03);
            }
            match s.drag.take() {
                Some(Drag::Node(i)) if click && !s.drag_moved => Some(s.nodes[i].path.clone()),
                _ => None,
            }
        });
        if let Some(path) = path {
            open(path);
        }
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        ev.prevent_default();
        let p = at(ev.client_x(), ev.client_y());
        let lines = if ev.delta_mode() == 0 { 1.0 } else { 40.0 };
        let dy = (ev.delta_y() * lines).clamp(-160.0, 160.0);
        eng.with_value(|e| e.change(|s| s.zoom_by(p.0, p.1, (-dy * 0.0015).exp())));
        tooltip.set(None);
    };
    let on_key = move |ev: web_sys::KeyboardEvent| {
        if ev.ctrl_key() || ev.alt_key() || ev.meta_key() {
            return;
        }
        let pan = |x, y| eng.with_value(|e| e.change(|s| s.pan(x, y)));
        match ev.key().as_str() {
            "+" | "=" => zoom_step(1.3),
            "-" => zoom_step(1.0 / 1.3),
            "0" => fit(),
            "ArrowLeft" => pan(60.0, 0.0),
            "ArrowRight" => pan(-60.0, 0.0),
            "ArrowUp" => pan(0.0, 60.0),
            "ArrowDown" => pan(0.0, -60.0),
            _ => return,
        }
        ev.prevent_default();
    };
    // Enter opens the only match, or brings all of them into view.
    let on_filter_key = move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
        "Enter" => {
            let single = eng.with_value(|e| {
                let mut s = e.st.borrow_mut();
                if s.filter.is_empty() {
                    return None;
                }
                let hits = s.matches();
                if let [one] = hits[..] {
                    return Some(s.nodes[one].path.clone());
                }
                if !hits.is_empty() {
                    s.cam = fit_camera(bounds(hits.iter().map(|&i| &s.nodes[i])), s.width, s.height);
                    s.auto_fit = false;
                }
                drop(s);
                e.wake();
                None
            });
            if let Some(path) = single {
                open(path);
            }
        }
        "Escape" if !filter.with_untracked(|f| f.is_empty()) => {
            ev.prevent_default();
            ev.stop_propagation();
            filter.set(String::new());
        }
        _ => {}
    };

    let roots = Memo::new(move |_| store.config.with(|c| c.roots.clone()));
    let stats = move || {
        if loading.get() {
            return "Loading\u{2026}".to_string();
        }
        match (found.get(), counts.get()) {
            (_, (0, _)) => String::new(),
            (Some(0), _) => "No matches".into(),
            (Some(1), _) => "1 match, Enter opens it".into(),
            (Some(n), _) => format!("{}, Enter shows them", plural(n, "match", "matches")),
            (None, (n, l)) => format!("{} \u{b7} {}", plural(n, "file", "files"), plural(l, "link", "links")),
        }
    };
    let last_name = move || last_here().map(|p| base_name(&p).to_string()).unwrap_or_default();

    view! {
        <div class="graph-view">
            <div class="graph-toolbar">
                <div class="seg" role="group" aria-label="Files shown">
                    <button class="seg-btn" class:active=move || !local.get()
                        aria-pressed=move || (!local.get()).to_string()
                        title="Show every linked file of the library"
                        on:click=move |_| show_local(false)>"All files"</button>
                    <button class="seg-btn" class:active=move || local.get()
                        aria-pressed=move || local.get().to_string()
                        disabled=move || last_here().is_none()
                        title=move || match last_here() {
                            Some(_) => format!("Show only files within two links of {}", last_name()),
                            None => "Open a file first to see what is linked around it".into(),
                        }
                        on:click=move |_| show_local(true)>"Around last file"</button>
                </div>
                {move || {
                    let rs = roots.get();
                    (rs.len() > 1).then(|| view! {
                        <select class="graph-select" aria-label="Library"
                            prop:value=move || root_sig.get().to_string()
                            on:change=move |ev| {
                                if let Ok(id) = event_target_value(&ev).parse::<u32>() {
                                    root_sig.set(id);
                                }
                            }>
                            {rs.into_iter().map(|r| {
                                let selected = r.id == root_sig.get_untracked();
                                view! { <option value=r.id.to_string() selected=selected>{r.name}</option> }
                            }).collect_view()}
                        </select>
                    })
                }}
                <input
                    class="graph-filter"
                    type="search"
                    placeholder="Find by name or folder\u{2026}"
                    aria-label="Find files in the graph"
                    prop:value=move || filter.get()
                    on:input=move |ev| filter.set(event_target_value(&ev))
                    on:keydown=on_filter_key
                />
                <span class="graph-stats" role="status">{stats}</span>
            </div>
            <div class="graph-stage">
                <canvas
                    class="graph-canvas"
                    class:over-file=move || over_file.get()
                    class:dragging=move || dragging.get()
                    node_ref=canvas_ref
                    tabindex="0"
                    role="img"
                    aria-label="Graph of linked files. Plus and minus zoom, 0 fits the view, arrow keys move it."
                    on:pointerdown=on_down
                    on:pointermove=on_move
                    on:pointerup=move |ev: web_sys::PointerEvent| if ev.button() == 0 { end_drag(true) }
                    on:pointercancel=move |_| end_drag(false)
                    on:pointerleave=move |_| {
                        tooltip.set(None);
                        over_file.set(false);
                        eng.with_value(|e| if e.st.borrow().hovered.is_some() { e.change(|s| s.hovered = None) });
                    }
                    on:dblclick=move |ev: web_sys::MouseEvent| {
                        let p = at(ev.client_x(), ev.client_y());
                        eng.with_value(|e| e.change(|s| if s.hit(p.0, p.1).is_none() {
                            s.zoom_by(p.0, p.1, if ev.shift_key() { 1.0 / 1.6 } else { 1.6 });
                        }));
                    }
                    on:wheel=on_wheel
                    on:keydown=on_key
                ></canvas>
                {move || notice.get().map(|n| {
                    let (title, text) = match &n {
                        Notice::NoLibrary => ("No library yet", "Add a folder in the sidebar to see how its files are linked.".to_string()),
                        Notice::NoLinks => ("No linked files yet", "Type [[ in a Markdown note to link it to another file. Files appear here once they are linked.".to_string()),
                        Notice::LastUnlinked => ("Nothing linked here", format!("{} has no links to or from other files.", last_name())),
                        Notice::Error(e) => ("The graph could not be loaded", e.clone()),
                    };
                    view! {
                        <div class="graph-empty">
                            <div class="empty-state">
                                <div class="big-icon">{icon_view("link", "")}</div>
                                <h2>{title}</h2>
                                <p class="muted">{text}</p>
                                {(n == Notice::LastUnlinked).then(|| view! {
                                    <button class="btn small" on:click=move |_| show_local(false)>"Show all files"</button>
                                })}
                            </div>
                        </div>
                    }
                })}
                {move || tooltip.get().map(|t| {
                    let mut meta = plural(t.degree, "linked file", "linked files");
                    if t.tag_count > 0 {
                        meta = format!("{meta} \u{b7} {}", plural(t.tag_count, "tag", "tags"));
                    }
                    if t.last {
                        meta = format!("{meta} \u{b7} last open file");
                    }
                    view! {
                        <div class="graph-tooltip" class:right=t.right>
                            <div class="graph-tt-title">{t.label}</div>
                            <div class="graph-tt-path">{t.path}</div>
                            <div class="graph-tt-meta">{meta}</div>
                        </div>
                    }
                })}
                <div class="graph-legend" aria-label="Legend" hidden=move || !last_shown.get() && legend.with(|l| l.is_empty())>
                    {move || legend.get().into_iter().map(|(name, dark, light)| view! {
                        <span class="graph-legend-item">
                            <span class="graph-legend-dot"
                                style=move || format!("background: {}", if store.theme.get() == "dark" { dark } else { light })></span>
                            {name}
                        </span>
                    }).collect_view()}
                    {move || last_shown.get().then(|| view! {
                        <span class="graph-legend-item"><span class="graph-legend-dot ring"></span>"Last open file"</span>
                    })}
                </div>
                <div class="graph-zoom" role="group" aria-label="Zoom" hidden=move || counts.get().0 == 0>
                    <button class="icon-btn" title="Zoom in (+)" aria-label="Zoom in" on:click=move |_| zoom_step(1.3)>{icon_view("plus", "")}</button>
                    <button class="icon-btn" title="Zoom out (-)" aria-label="Zoom out" on:click=move |_| zoom_step(1.0 / 1.3)>{icon_view("minus", "")}</button>
                    <button class="icon-btn" title="Fit to view (0)" aria-label="Fit to view" on:click=move |_| fit()>{icon_view("expand", "")}</button>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notedeck_types::{GraphEdge, GraphNode};

    fn graph(n: usize, links: &[(usize, usize)]) -> GraphState {
        let id = |i: usize| format!("n{i}.md");
        let data = GraphData {
            nodes: (0..n).map(|i| GraphNode { id: id(i), path: id(i), label: format!("n{i}"), ext: "md".into(), ..Default::default() }).collect(),
            edges: links.iter().map(|&(a, b)| GraphEdge { source: id(a), target: id(b), kind: String::new() }).collect(),
        };
        let mut s = GraphState::default();
        (s.all_nodes, s.all_edges) = build_sim(&data, &[]);
        rebuild_view(&mut s);
        s
    }

    #[test]
    fn equal_titles_get_their_extension_or_folder() {
        let names = display_names(&[
            ("Plan", "md", "a/Plan.md"),
            ("Paper", "md", "Paper.md"),
            ("Paper", "pdf", "Paper.pdf"),
            ("Intro", "md", "Thesis/Intro.md"),
            ("Intro", "md", "Talk/Intro.md"),
        ]);
        let full: Vec<&str> = names.iter().map(|n| n.0.as_str()).collect();
        assert_eq!(full, ["Plan", "Paper .md", "Paper .pdf", "Intro \u{b7} Thesis", "Intro \u{b7} Talk"]);
        let long = display_names(&[("Conference talk with a very long title that goes on", "md", "x.md")]);
        assert_eq!(long[0].1, "Conference talk with\u{2026}goes on");
    }

    #[test]
    fn links_in_both_directions_count_once() {
        let s = graph(3, &[(0, 1), (1, 0), (1, 1), (1, 2)]);
        assert_eq!(s.edges, [(0, 1), (1, 2)]);
        assert_eq!(s.nodes.iter().map(|n| n.degree).collect::<Vec<_>>(), [1, 2, 1]);
    }

    #[test]
    fn layout_settles_with_files_apart() {
        for n in [2usize, 60, 900] {
            let links: Vec<_> = (1..n).map(|i| (i, i / 4)).collect();
            let mut s = graph(n, &links);
            let mut steps = 0;
            while moving(&s) {
                step_physics(&mut s);
                steps += 1;
                assert!(steps < 400);
            }
            let (l, t, r, b) = bounds(&s.nodes);
            assert!([l, t, r, b].iter().all(|v| v.is_finite()));
            let near = (1..n).filter(|&i| (s.nodes[i].x - s.nodes[0].x).hypot(s.nodes[i].y - s.nodes[0].y) < 5.0).count();
            assert_eq!(near, 0);
        }
    }

    #[test]
    fn the_part_around_a_file_reaches_two_links() {
        let mut s = graph(6, &[(0, 1), (1, 2), (2, 3), (4, 5)]);
        s.local = true;
        s.last = Some("n0.md".into());
        rebuild_view(&mut s);
        assert_eq!(s.nodes.iter().map(|n| n.path.as_str()).collect::<Vec<_>>(), ["n0.md", "n1.md", "n2.md"]);
        assert_eq!(s.edges, [(0, 1), (1, 2)]);
        s.last = Some("gone.md".into());
        rebuild_view(&mut s);
        assert!(s.nodes.is_empty());
    }

    #[test]
    fn fit_shows_the_box_and_zoom_keeps_the_pointer_place() {
        let cam = fit_camera((-300.0, -100.0, 500.0, 900.0), 900.0, 700.0);
        for (x, y) in [(-300.0, -100.0), (500.0, 900.0)] {
            let (sx, sy) = (x * cam.zoom + cam.x, y * cam.zoom + cam.y);
            assert!((0.0..=900.0).contains(&sx) && (0.0..=700.0).contains(&sy));
        }
        let z = zoom_at(cam, 200.0, 150.0, 1.5, 0.01);
        let world = |c: Camera| ((200.0 - c.x) / c.zoom, (150.0 - c.y) / c.zoom);
        let (a, b) = (world(cam), world(z));
        assert!((a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6);
    }

    #[test]
    fn labels_move_to_a_free_side() {
        let rect = |side| label_rect(side, 100.0, 100.0, 5.0, 40.0);
        assert_eq!(place(0, rect, |_| true).map(|p| p.0), Some(0));
        assert_eq!(place(2, rect, |_| true).map(|p| p.0), Some(2));
        let below = rect(0);
        assert_eq!(place(0, rect, |r| !overlaps(r, &below)).map(|p| p.0), Some(1));
        assert!(place(0, rect, |_| false).is_none());
    }
}
