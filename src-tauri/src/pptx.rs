//! PowerPoint (.pptx) → HTML slides in pure Rust (zip + quick-xml), replacing pptx-browser.
//!
//! Every slide becomes a self-contained fragment: a `container-type:inline-size` box with the
//! deck's aspect ratio whose shapes are absolutely positioned in percentages and sized in `cqw`
//! (1% of the slide width), so it scales to any card width. Supported: shapes (rectangles,
//! rounded rectangles, ellipses, a set of polygon presets, custom geometry paths, lines and
//! connectors as straight lines), solid / gradient / picture fills, outlines, text bodies with
//! inherited placeholder positions and text styles (slide → layout → master → presentation
//! defaults), bullets and numbering, hyperlinks (http/https/mailto only), pictures with
//! cropping, tables (spans, fills, borders, a Medium-Style-2-like fallback for table styles),
//! groups, slide / layout / master backgrounds and the layout's and master's decorative shapes.
//! Not supported: charts, SmartArt, WordArt effects, shadows, arrowheads, vertical text, preset
//! shapes beyond the table below (they fall back to rectangles), animations, speaker notes.
//!
//! All text is HTML-escaped and only validated CSS values are emitted (numbers are parsed and
//! re-formatted, colours are rebuilt from components, font names are filtered), so the result can
//! go straight into the app DOM. Images are referenced as
//! `<notefile base>__docx/<token>/<zip entry>` (the route shared with Word documents) and served
//! by `protocol.rs` from the .pptx, limited to the entries returned in [`Rendered::media`].

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::path::Path;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use zip::ZipArchive;

pub use notedeck_types::PptxPreview;
use crate::docx::{esc, format_num, hex_color, safe_font, El, Pkg, Rels, IMAGE_EXTS};

const MAX_SLIDES: usize = 1000;
const MAX_SHAPES_PER_SLIDE: usize = 4000;
const MAX_DEPTH: usize = 12;
const EMU_PER_PT: f64 = 12700.0;


pub struct Rendered {
    pub preview: PptxPreview,
    /// Zip entries the HTML references as images (the only ones the protocol will serve).
    pub media: HashSet<String>,
}

// ------------------------------------------------------------------ numbers and colours

/// A finite number from an attribute, bounded so later arithmetic cannot overflow.
fn num(v: Option<&str>) -> Option<f64> {
    v.and_then(|s| s.trim().parse::<f64>().ok()).filter(|n| n.is_finite()).map(|n| n.clamp(-1e10, 1e10))
}

fn flag(v: Option<&str>) -> Option<bool> {
    v.map(|s| matches!(s, "1" | "true" | "on"))
}

#[derive(Clone, Copy, Debug)]
struct Rgba {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
}

impl Rgba {
    fn rgb(r: f64, g: f64, b: f64) -> Self {
        Rgba { r, g, b, a: 1.0 }
    }

    fn css(&self) -> String {
        let q = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        if self.a >= 0.999 {
            format!("#{:02x}{:02x}{:02x}", q(self.r), q(self.g), q(self.b))
        } else {
            format!("rgba({},{},{},{:.3})", q(self.r), q(self.g), q(self.b), self.a.clamp(0.0, 1.0))
        }
    }

    fn hsl(&self) -> (f64, f64, f64) {
        let (r, g, b) = (self.r / 255.0, self.g / 255.0, self.b / 255.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        if (max - min).abs() < 1e-9 {
            return (0.0, 0.0, l);
        }
        let d = max - min;
        let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
        let h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        (h / 6.0, s, l)
    }

    fn from_hsl(h: f64, s: f64, l: f64, a: f64) -> Self {
        if s <= 1e-9 {
            return Rgba { r: l * 255.0, g: l * 255.0, b: l * 255.0, a };
        }
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let f = |mut t: f64| {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            let v = if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            };
            v * 255.0
        };
        Rgba { r: f(h + 1.0 / 3.0), g: f(h), b: f(h - 1.0 / 3.0), a }
    }
}

fn parse_hex(v: &str) -> Option<Rgba> {
    let h = hex_color(v)?;
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(f64::from);
    Some(Rgba::rgb(c(1)?, c(3)?, c(5)?))
}

fn preset_color(v: &str) -> Option<Rgba> {
    let hex = match v {
        "black" => "000000",
        "white" => "ffffff",
        "red" => "ff0000",
        "green" => "008000",
        "blue" => "0000ff",
        "yellow" => "ffff00",
        "cyan" | "aqua" => "00ffff",
        "magenta" | "fuchsia" => "ff00ff",
        "gray" | "grey" => "808080",
        "darkGray" | "dkGray" => "a9a9a9",
        "lightGray" | "ltGray" => "d3d3d3",
        "orange" => "ffa500",
        "purple" => "800080",
        "brown" => "a52a2a",
        "pink" => "ffc0cb",
        "navy" => "000080",
        "maroon" => "800000",
        "olive" => "808000",
        "teal" => "008080",
        "silver" => "c0c0c0",
        "lime" => "00ff00",
        _ => return None,
    };
    parse_hex(hex)
}

// ------------------------------------------------------------------ theme and colour context

#[derive(Default)]
struct Theme {
    colors: HashMap<String, Rgba>,
    major: Option<String>,
    minor: Option<String>,
}

impl Theme {
    fn parse(root: Option<El>) -> Self {
        let mut t = Theme::default();
        for (k, v) in [
            ("dk1", "000000"), ("lt1", "ffffff"), ("dk2", "44546a"), ("lt2", "e7e6e6"),
            ("accent1", "4472c4"), ("accent2", "ed7d31"), ("accent3", "a5a5a5"), ("accent4", "ffc000"),
            ("accent5", "5b9bd5"), ("accent6", "70ad47"), ("hlink", "0563c1"), ("folHlink", "954f72"),
        ] {
            t.colors.extend(parse_hex(v).map(|c| (k.to_string(), c)));
        }
        let Some(root) = root else { return t };
        let Some(te) = root.child("theme").and_then(|t| t.child("themeElements")) else { return t };
        if let Some(cs) = te.child("clrScheme") {
            for c in cs.els() {
                let v = c.child("srgbClr").and_then(|e| e.attr("val")).or_else(|| c.child("sysClr").and_then(|e| e.attr("lastClr")));
                if let Some(rgb) = v.and_then(parse_hex) {
                    t.colors.insert(c.name.clone(), rgb);
                }
            }
        }
        if let Some(fs) = te.child("fontScheme") {
            let face = |k: &str| {
                fs.child(k)
                    .and_then(|f| f.child("latin"))
                    .and_then(|l| l.attr("typeface"))
                    .and_then(safe_font)
            };
            t.major = face("majorFont");
            t.minor = face("minorFont");
        }
        t
    }
}

struct ColorCtx {
    theme: Theme,
    clr_map: HashMap<String, String>,
}

impl ColorCtx {
    fn new(theme: Theme, master: Option<&El>) -> Self {
        let mut clr_map = HashMap::new();
        if let Some(m) = master.and_then(|m| m.child("sldMaster")).and_then(|m| m.child("clrMap")) {
            for k in ["bg1", "tx1", "bg2", "tx2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"] {
                if let Some(v) = m.attr(k) {
                    clr_map.insert(k.to_string(), v.to_string());
                }
            }
        }
        ColorCtx { theme, clr_map }
    }

    fn scheme(&self, name: &str) -> Option<Rgba> {
        let mapped = self.clr_map.get(name).map(String::as_str).unwrap_or(name);
        let mapped = match mapped {
            "bg1" => "lt1",
            "tx1" => "dk1",
            "bg2" => "lt2",
            "tx2" => "dk2",
            m => m,
        };
        self.theme.colors.get(mapped).copied()
    }

    /// One colour element (`srgbClr`, `schemeClr`, …) with its transforms applied.
    fn color_el(&self, e: &El, ph: Option<Rgba>) -> Option<Rgba> {
        let mut c = match e.name.as_str() {
            "srgbClr" => parse_hex(e.attr("val")?)?,
            "schemeClr" => match e.attr("val")? {
                "phClr" => ph?,
                v => self.scheme(v)?,
            },
            "sysClr" => match e.attr("lastClr").and_then(parse_hex) {
                Some(c) => c,
                None => match e.attr("val") {
                    Some("window") => Rgba::rgb(255.0, 255.0, 255.0),
                    _ => Rgba::rgb(0.0, 0.0, 0.0),
                },
            },
            "prstClr" => preset_color(e.attr("val")?)?,
            _ => return None,
        };
        for t in e.els() {
            let Some(v) = num(t.attr("val")).map(|v| v / 100000.0) else { continue };
            match t.name.as_str() {
                "lumMod" | "lumOff" | "satMod" => {
                    let (h, mut s, mut l) = c.hsl();
                    match t.name.as_str() {
                        "lumMod" => l = (l * v).clamp(0.0, 1.0),
                        "lumOff" => l = (l + v).clamp(0.0, 1.0),
                        _ => s = (s * v).clamp(0.0, 1.0),
                    }
                    c = Rgba::from_hsl(h, s, l, c.a);
                }
                "tint" => {
                    let v = v.clamp(0.0, 1.0);
                    c = Rgba { r: c.r * v + 255.0 * (1.0 - v), g: c.g * v + 255.0 * (1.0 - v), b: c.b * v + 255.0 * (1.0 - v), a: c.a };
                }
                "shade" => {
                    let v = v.clamp(0.0, 1.0);
                    c = Rgba { r: c.r * v, g: c.g * v, b: c.b * v, a: c.a };
                }
                "alpha" => c.a = v.clamp(0.0, 1.0),
                _ => {}
            }
        }
        Some(c)
    }

    /// First colour child of `e` (e.g. a `solidFill` or `schemeClr` holder).
    fn first_color(&self, e: &El, ph: Option<Rgba>) -> Option<Rgba> {
        e.els().find_map(|c| self.color_el(c, ph))
    }

    fn font(&self, face: &str) -> Option<String> {
        match face {
            "+mj-lt" => self.theme.major.clone(),
            "+mn-lt" => self.theme.minor.clone(),
            f if f.starts_with('+') => None,
            f => safe_font(f),
        }
    }
}

// ------------------------------------------------------------------ text styles

#[derive(Clone, Default, Debug)]
struct RPr {
    /// Points.
    sz: Option<f64>,
    b: Option<bool>,
    i: Option<bool>,
    u: Option<bool>,
    strike: Option<bool>,
    cap: Option<bool>,
    baseline: Option<f64>,
    color: Option<String>,
    font: Option<String>,
}

impl RPr {
    fn merge(&mut self, o: &RPr) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(sz, b, i, u, strike, cap, baseline, color, font);
    }
}

#[derive(Clone, Debug)]
enum Bullet {
    None,
    Char(String),
    Auto(String, u32),
}

#[derive(Clone, Copy, Debug)]
enum Spc {
    /// Fraction of the line (1.0 = 100%).
    Pct(f64),
    Pts(f64),
}

#[derive(Clone, Default, Debug)]
struct Lvl {
    algn: Option<&'static str>,
    mar_l: Option<f64>,
    indent: Option<f64>,
    bullet: Option<Bullet>,
    bu_color: Option<String>,
    bef: Option<Spc>,
    aft: Option<Spc>,
    line: Option<Spc>,
    rpr: RPr,
}

impl Lvl {
    fn merge(&mut self, o: &Lvl) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f.clone(); } )* };
        }
        take!(algn, mar_l, indent, bullet, bu_color, bef, aft, line);
        self.rpr.merge(&o.rpr);
    }
}

/// Wingdings/Symbol bullet glyphs mapped to Unicode.
fn bullet_glyph(c: char, symbolic: bool) -> String {
    let m = match c {
        'Ø' => '➢',
        '§' => '▪',
        '·' | '•' => '•',
        'ü' => '✓',
        'v' => '❖',
        'q' => '❑',
        'l' => '●',
        'n' => '■',
        'o' if symbolic => '◦',
        '\u{F000}'..='\u{F0FF}' => '•',
        c if c.is_control() => '•',
        c => c,
    };
    m.to_string()
}

impl ColorCtx {
    fn rpr(&self, e: Option<&El>) -> RPr {
        let Some(e) = e else { return RPr::default() };
        RPr {
            sz: num(e.attr("sz")).filter(|v| *v > 0.0 && *v <= 400000.0).map(|v| v / 100.0),
            b: flag(e.attr("b")),
            i: flag(e.attr("i")),
            u: e.attr("u").map(|v| v != "none"),
            strike: e.attr("strike").map(|v| v != "noStrike"),
            cap: e.attr("cap").map(|v| v == "all"),
            baseline: num(e.attr("baseline")),
            color: e.child("solidFill").and_then(|f| self.first_color(f, None)).map(|c| c.css()),
            font: e.child("latin").and_then(|l| l.attr("typeface")).and_then(|t| self.font(t)),
        }
    }

    fn spc(&self, e: Option<&El>) -> Option<Spc> {
        let e = e?;
        if let Some(p) = e.child("spcPct").and_then(|p| num(p.attr("val"))) {
            return Some(Spc::Pct((p / 100000.0).clamp(0.0, 10.0)));
        }
        e.child("spcPts").and_then(|p| num(p.attr("val"))).map(|v| Spc::Pts((v / 100.0).clamp(0.0, 1000.0)))
    }

    /// A `lvlNpPr` / `pPr` element.
    fn lvl(&self, e: &El) -> Lvl {
        let bullet = if e.child("buNone").is_some() {
            Some(Bullet::None)
        } else if let Some(b) = e.child("buChar") {
            let symbolic = e
                .child("buFont")
                .and_then(|f| f.attr("typeface"))
                .is_some_and(|t| t.to_ascii_lowercase().contains("wingdings") || t.to_ascii_lowercase().contains("symbol"));
            let c = b.attr("char").and_then(|c| c.chars().next()).unwrap_or('•');
            Some(Bullet::Char(bullet_glyph(c, symbolic)))
        } else if let Some(b) = e.child("buAutoNum") {
            let start = num(b.attr("startAt")).filter(|v| *v >= 1.0 && *v < 100000.0).map_or(1, |v| v as u32);
            Some(Bullet::Auto(b.attr("type").unwrap_or("arabicPeriod").to_string(), start))
        } else {
            None
        };
        Lvl {
            algn: e.attr("algn").and_then(|a| match a {
                "l" => Some("left"),
                "ctr" => Some("center"),
                "r" => Some("right"),
                "just" | "justLow" | "dist" | "thaiDist" => Some("justify"),
                _ => None,
            }),
            mar_l: num(e.attr("marL")).filter(|v| *v >= 0.0),
            indent: num(e.attr("indent")),
            bullet,
            bu_color: e.child("buClr").and_then(|c| self.first_color(c, None)).map(|c| c.css()),
            bef: self.spc(e.child("spcBef")),
            aft: self.spc(e.child("spcAft")),
            line: self.spc(e.child("lnSpc")),
            rpr: self.rpr(e.child("defRPr")),
        }
    }

    /// The nine level styles of an element holding `lvl1pPr` … `lvl9pPr` (a `lstStyle`,
    /// `defaultTextStyle`, `titleStyle`, …).
    fn lvls(&self, e: Option<&El>) -> Vec<Lvl> {
        (1..=9).map(|i| e.and_then(|e| e.child(&format!("lvl{i}pPr"))).map(|p| self.lvl(p)).unwrap_or_default()).collect()
    }
}

fn font_family(f: &str) -> String {
    let l = f.to_ascii_lowercase();
    let generic = if ["courier", "consolas", "mono", "menlo"].iter().any(|k| l.contains(k)) {
        "monospace"
    } else if ["times", "georgia", "cambria", "garamond", "serif", "palatino", "book"].iter().any(|k| l.contains(k)) && !l.contains("sans") {
        "serif"
    } else {
        "sans-serif"
    };
    if generic == "sans-serif" {
        format!("'{f}',Carlito,'Liberation Sans',sans-serif")
    } else {
        format!("'{f}',{generic}")
    }
}

// ------------------------------------------------------------------ geometry

#[derive(Clone, Copy, Debug)]
struct Xfrm {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    rot: f64,
    flip_h: bool,
    flip_v: bool,
}

fn read_xfrm(e: Option<&El>) -> Option<Xfrm> {
    let e = e?;
    let off = e.child("off")?;
    let ext = e.child("ext")?;
    Some(Xfrm {
        x: num(off.attr("x"))?,
        y: num(off.attr("y"))?,
        w: num(ext.attr("cx"))?.max(0.0),
        h: num(ext.attr("cy"))?.max(0.0),
        rot: num(e.attr("rot")).map_or(0.0, |r| r / 60000.0),
        flip_h: flag(e.attr("flipH")).unwrap_or(false),
        flip_v: flag(e.attr("flipV")).unwrap_or(false),
    })
}

/// Maps a group's child coordinates to slide coordinates: `abs = o + child * s`.
#[derive(Clone, Copy, Debug)]
struct Tf {
    ox: f64,
    oy: f64,
    sx: f64,
    sy: f64,
}

impl Tf {
    const ID: Tf = Tf { ox: 0.0, oy: 0.0, sx: 1.0, sy: 1.0 };

    fn apply(&self, x: Xfrm) -> Xfrm {
        Xfrm { x: self.ox + x.x * self.sx, y: self.oy + x.y * self.sy, w: x.w * self.sx, h: x.h * self.sy, ..x }
    }

    fn group(&self, e: &El) -> Option<Tf> {
        let xf = e.child("grpSpPr")?.child("xfrm")?;
        let g = self.apply(read_xfrm(Some(xf))?);
        let (cx, cy) = (num(xf.child("chOff")?.attr("x"))?, num(xf.child("chOff")?.attr("y"))?);
        let (cw, ch) = (num(xf.child("chExt")?.attr("cx"))?, num(xf.child("chExt")?.attr("cy"))?);
        let sx = if cw > 0.0 { g.w / cw } else { 1.0 };
        let sy = if ch > 0.0 { g.h / ch } else { 1.0 };
        Some(Tf { ox: g.x - cx * sx, oy: g.y - cy * sy, sx, sy })
    }
}

/// Preset shapes drawn as polygons on a 100×100 grid.
fn preset_points(prst: &str) -> Option<&'static str> {
    Some(match prst {
        "triangle" => "50,0 100,100 0,100",
        "rtTriangle" => "0,0 100,100 0,100",
        "diamond" => "50,0 100,50 50,100 0,50",
        "pentagon" | "regularPentagon" => "50,0 100,38 81,100 19,100 0,38",
        "hexagon" => "25,0 75,0 100,50 75,100 25,100 0,50",
        "parallelogram" => "25,0 100,0 75,100 0,100",
        "trapezoid" => "25,0 75,0 100,100 0,100",
        "rightArrow" => "0,25 60,25 60,0 100,50 60,100 60,75 0,75",
        "leftArrow" => "100,25 40,25 40,0 0,50 40,100 40,75 100,75",
        "upArrow" => "25,100 25,40 0,40 50,0 100,40 75,40 75,100",
        "downArrow" => "25,0 75,0 75,60 100,60 50,100 0,60 25,60",
        "chevron" => "0,0 70,0 100,50 70,100 0,100 30,50",
        "homePlate" => "0,0 75,0 100,50 75,100 0,100",
        "plus" | "mathPlus" => "35,0 65,0 65,35 100,35 100,65 65,65 65,100 35,100 35,65 0,65 0,35 35,35",
        "star5" => "50,0 61,35 98,35 68,57 79,91 50,70 21,91 32,57 2,35 39,35",
        _ => return None,
    })
}

#[derive(Clone, Debug)]
struct Line {
    color: String,
    /// EMU.
    w: f64,
    dash: &'static str,
}

#[derive(Clone, Debug)]
struct FillCss {
    /// Value for the CSS `background` property.
    bg: String,
    /// A plain colour standing in for it inside SVG.
    solid: Option<String>,
}

enum Fill {
    None,
    Css(FillCss),
}

// ------------------------------------------------------------------ package parts

struct MasterPart {
    root: El,
    rels: Rels,
    cc: ColorCtx,
    pres: Vec<Lvl>,
    title: Vec<Lvl>,
    body: Vec<Lvl>,
    other: Vec<Lvl>,
}

struct LayoutPart {
    root: El,
    rels: Rels,
    master: Option<String>,
}

fn tree_of<'a>(root: &'a El, top: &str) -> Option<&'a El> {
    root.child(top)?.child("cSld")?.child("spTree")
}

fn rel_to<'a>(rels: &'a Rels, prefix: &str) -> Option<&'a String> {
    let mut found: Vec<&String> = rels.values().filter(|r| !r.external && r.target.starts_with(prefix)).map(|r| &r.target).collect();
    found.sort();
    found.into_iter().next()
}

fn load_master(pkg: &mut Pkg, name: &str, pres_default: Option<&El>) -> Option<MasterPart> {
    let root = pkg.part(name)?;
    let rels = pkg.rels(name);
    let theme = rel_to(&rels, "ppt/theme/").map(|t| Theme::parse(pkg.part(t))).unwrap_or_default();
    let cc = ColorCtx::new(theme, Some(&root));
    let tx = root.child("sldMaster").and_then(|m| m.child("txStyles"));
    let pres = cc.lvls(pres_default);
    let title = cc.lvls(tx.and_then(|t| t.child("titleStyle")));
    let body = cc.lvls(tx.and_then(|t| t.child("bodyStyle")));
    let other = cc.lvls(tx.and_then(|t| t.child("otherStyle")));
    Some(MasterPart { root, rels, cc, pres, title, body, other })
}

/// Placeholder type grouped by how text styling treats it.
fn norm_ty(t: Option<&str>) -> &str {
    match t {
        None | Some("body") | Some("obj") | Some("subTitle") => "body",
        Some("ctrTitle") | Some("title") => "title",
        Some(o) => o,
    }
}

fn ph_of(sp: &El) -> Option<&El> {
    sp.child("nvSpPr")?.child("nvPr")?.child("ph")
}

/// The placeholder `sp` in `tree` that a slide/layout placeholder inherits from.
fn find_ph<'e>(tree: &'e El, ph: &El, idx_first: bool) -> Option<&'e El> {
    let (ty, idx) = (ph.attr("type"), ph.attr("idx"));
    let cands: Vec<(&El, &El)> = tree.children("sp").filter_map(|sp| Some((sp, ph_of(sp)?))).collect();
    if idx_first {
        if let Some(i) = idx.filter(|i| *i != "0") {
            if let Some((sp, _)) = cands.iter().find(|(_, p)| p.attr("idx") == Some(i)) {
                return Some(sp);
            }
        }
    }
    let same: Vec<&(&El, &El)> = cands.iter().filter(|(_, p)| norm_ty(p.attr("type")) == norm_ty(ty)).collect();
    same.iter().find(|(_, p)| p.attr("idx") == idx).or(same.first()).map(|(sp, _)| *sp)
}

// ------------------------------------------------------------------ renderer

struct R<'a> {
    w: f64,
    h: f64,
    m: &'a MasterPart,
    layout_tree: Option<&'a El>,
    master_tree: Option<&'a El>,
    rels: &'a Rels,
    names: &'a HashSet<String>,
    media_base: &'a str,
    media: &'a mut HashSet<String>,
    /// Rendering the slide itself (placeholders inherit) rather than layout/master decoration.
    inherit: bool,
    count: usize,
    /// Default text colour (`tx1`).
    tx1: String,
}

/// What a placeholder shape inherits.
struct Inh<'a> {
    xfrm: Option<Xfrm>,
    body_prs: Vec<&'a El>,
    lsts: Vec<&'a El>,
    ty: &'a str,
}

impl<'a> R<'a> {
    fn cc(&self) -> &'a ColorCtx {
        &self.m.cc
    }

    fn cq(&self, emu: f64) -> String {
        format!("{:.3}cqw", emu / self.w * 100.0)
    }

    fn pt_cq(&self, pt: f64) -> String {
        self.cq(pt * EMU_PER_PT)
    }

    fn image_url(&mut self, rid: &str) -> Option<String> {
        let rel = self.rels.get(rid).filter(|r| !r.external)?;
        let ext = rel.target.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
        if !IMAGE_EXTS.contains(&ext.as_str()) || !self.names.contains(&rel.target) {
            return None;
        }
        let enc: Vec<String> = rel.target.split('/').map(|s| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()).collect();
        let url = format!("{}{}", self.media_base, enc.join("/"));
        self.media.insert(rel.target.clone());
        Some(url)
    }

    // ---- fills and lines

    /// The fill declared directly inside `parent` (`spPr`, `bgPr`, `tcPr`, …), if any.
    fn fill_of(&mut self, parent: &El, ph: Option<Rgba>) -> Option<Fill> {
        for e in parent.els() {
            match e.name.as_str() {
                "noFill" => return Some(Fill::None),
                "solidFill" => {
                    let c = self.cc().first_color(e, ph)?.css();
                    return Some(Fill::Css(FillCss { bg: c.clone(), solid: Some(c) }));
                }
                "gradFill" => {
                    let mut stops: Vec<(f64, String)> = Vec::new();
                    for gs in e.child("gsLst").into_iter().flat_map(|l| l.children("gs")).take(16) {
                        if let (Some(p), Some(c)) = (num(gs.attr("pos")), self.cc().first_color(gs, ph)) {
                            stops.push(((p / 1000.0).clamp(0.0, 100.0), c.css()));
                        }
                    }
                    let first = stops.first().map(|s| s.1.clone())?;
                    let list: Vec<String> = stops.iter().map(|(p, c)| format!("{c} {p:.1}%")).collect();
                    let bg = if let Some(l) = e.child("lin") {
                        let ang = num(l.attr("ang")).unwrap_or(0.0) / 60000.0 + 90.0;
                        format!("linear-gradient({ang:.1}deg,{})", list.join(","))
                    } else {
                        format!("radial-gradient(circle,{})", list.join(","))
                    };
                    return Some(Fill::Css(FillCss { bg, solid: Some(first) }));
                }
                "blipFill" => {
                    let url = e.child("blip").and_then(|b| b.attr("embed")).and_then(|r| self.image_url(r));
                    return Some(match url {
                        Some(u) => Fill::Css(FillCss { bg: format!("url(\"{u}\") center / 100% 100% no-repeat"), solid: None }),
                        None => Fill::None,
                    });
                }
                "pattFill" => {
                    let c = e.child("fgClr").and_then(|f| self.cc().first_color(f, ph)).map(|c| c.css())?;
                    return Some(Fill::Css(FillCss { bg: c.clone(), solid: Some(c) }));
                }
                _ => {}
            }
        }
        None
    }

    fn style_color(&self, style: Option<&El>, which: &str) -> Option<(f64, Rgba)> {
        let r = style?.child(which)?;
        let idx = num(r.attr("idx")).unwrap_or(0.0);
        let c = self.cc().first_color(r, None)?;
        Some((idx, c))
    }

    fn line_of(&self, sppr: Option<&El>, style: Option<&El>) -> Option<Line> {
        let ln = sppr.and_then(|s| s.child("ln"));
        if ln.is_some_and(|l| l.child("noFill").is_some()) {
            return None;
        }
        let ph = self.style_color(style, "lnRef");
        let color = ln
            .and_then(|l| l.child("solidFill"))
            .and_then(|f| self.cc().first_color(f, ph.map(|p| p.1)))
            .map(|c| c.css())
            .or_else(|| ph.filter(|(idx, _)| *idx > 0.0).map(|(_, c)| c.css()))?;
        let w = ln.and_then(|l| num(l.attr("w"))).unwrap_or(12700.0).clamp(0.0, 2.0e6);
        let w = if w < 3175.0 { 6350.0 } else { w };
        let dash = match ln.and_then(|l| l.child("prstDash")).and_then(|d| d.attr("val")) {
            Some("dash" | "lgDash" | "sysDash" | "lgDashDot" | "dashDot") => "dashed",
            Some("dot" | "sysDot" | "sysDashDot") => "dotted",
            _ => "solid",
        };
        Some(Line { color, w, dash })
    }

    fn background(&mut self, tree_root: &El, top: &str) -> Option<String> {
        let bg = tree_root.child(top)?.child("cSld")?.child("bg")?;
        if let Some(pr) = bg.child("bgPr") {
            return match self.fill_of(pr, None)? {
                Fill::Css(f) => Some(f.bg),
                Fill::None => None,
            };
        }
        let r = bg.child("bgRef")?;
        self.cc().first_color(r, None).map(|c| c.css())
    }

    // ---- shared box style

    fn box_style(&self, x: &Xfrm) -> String {
        let mut s = format!(
            "left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%;",
            x.x / self.w * 100.0,
            x.y / self.h * 100.0,
            x.w / self.w * 100.0,
            x.h / self.h * 100.0
        );
        let rot = x.rot.rem_euclid(360.0);
        if rot != 0.0 {
            let _ = write!(s, "transform:rotate({rot:.2}deg);");
        }
        s
    }

    // ---- trees

    fn tree(&mut self, tree: &El, tf: Tf, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for e in tree.els() {
            if self.count >= MAX_SHAPES_PER_SLIDE {
                return;
            }
            match e.name.as_str() {
                "sp" => self.sp(e, tf, out),
                "pic" => self.pic(e, tf, out),
                "cxnSp" => self.connector(e, tf, out),
                "graphicFrame" => self.frame(e, tf, out),
                "grpSp" => {
                    let inner = tf.group(e).unwrap_or(tf);
                    self.tree(e, inner, out, depth + 1);
                }
                "AlternateContent" => {
                    if let Some(c) = e.child("Choice").or_else(|| e.child("Fallback")) {
                        self.tree(c, tf, out, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    /// Resolve the placeholder chain of a slide shape.
    fn placeholder(&self, ph: &El) -> Inh<'a> {
        let lay = self.layout_tree.and_then(|t| find_ph(t, ph, true));
        let lay_ph = lay.and_then(ph_of).unwrap_or(ph);
        let mas = self.master_tree.and_then(|t| find_ph(t, lay_ph, false)).or_else(|| self.master_tree.and_then(|t| find_ph(t, ph, false)));
        let sppr = |s: Option<&'a El>| s.and_then(|s| s.child("spPr")).and_then(|p| p.child("xfrm"));
        let xfrm = read_xfrm(sppr(lay)).or_else(|| read_xfrm(sppr(mas)));
        let tb = |s: Option<&'a El>| s.and_then(|s| s.child("txBody"));
        let mut body_prs = Vec::new();
        let mut lsts = Vec::new();
        for s in [mas, lay] {
            if let Some(b) = tb(s) {
                body_prs.extend(b.child("bodyPr"));
                lsts.extend(b.child("lstStyle"));
            }
        }
        let ty = match norm_ty(lay_ph.attr("type").or(ph.attr("type"))) {
            "title" => "title",
            "body" => "body",
            _ => "other",
        };
        Inh { xfrm, body_prs, lsts, ty }
    }

    fn sp(&mut self, e: &El, tf: Tf, out: &mut String) {
        let ph = if self.inherit { ph_of(e) } else if ph_of(e).is_some() { return } else { None };
        let sppr = e.child("spPr");
        let style = e.child("style");
        let inh = ph.map(|p| self.placeholder(p));
        let own = read_xfrm(sppr.and_then(|s| s.child("xfrm")));
        let xf = match (own, inh.as_ref().and_then(|i| i.xfrm)) {
            (Some(x), _) => tf.apply(x),
            (None, Some(x)) => Tf::ID.apply(x),
            (None, None) if ph.is_some() => Xfrm { x: self.w * 0.05, y: self.h * 0.05, w: self.w * 0.9, h: self.h * 0.9, rot: 0.0, flip_h: false, flip_v: false },
            (None, None) => return,
        };
        self.count += 1;

        let prst = sppr.and_then(|s| s.child("prstGeom")).and_then(|g| g.attr("prst")).unwrap_or("rect");
        let cust = sppr.and_then(|s| s.child("custGeom"));
        let style_fill = self.style_color(style, "fillRef");
        let fill = sppr.and_then(|s| self.fill_of(s, style_fill.map(|f| f.1))).or_else(|| {
            style_fill.filter(|(i, _)| *i > 0.0).map(|(_, c)| {
                let c = c.css();
                Fill::Css(FillCss { bg: c.clone(), solid: Some(c) })
            })
        });
        let fill = match fill {
            Some(Fill::Css(f)) => Some(f),
            _ => None,
        };
        let line = self.line_of(sppr, style);

        if matches!(prst, "line" | "straightConnector1") && cust.is_none() {
            self.line_shape(&xf, line.as_ref(), out);
            return;
        }

        // Text first: shapes with neither text nor paint produce nothing.
        let mut text = String::new();
        if let Some(tb) = e.child("txBody") {
            self.text_shape(tb, inh.as_ref(), style, &mut text);
        }
        if fill.is_none() && line.is_none() && text.is_empty() {
            return;
        }

        let mut st = self.box_style(&xf);
        let svg = cust.is_some() || preset_points(prst).is_some();
        let mut inner = String::new();
        if svg {
            inner = self.svg_shape(cust, prst, fill.as_ref(), line.as_ref());
        } else {
            if let Some(f) = &fill {
                let _ = write!(st, "background:{};", f.bg);
            }
            if let Some(l) = &line {
                let _ = write!(st, "border:{} {} {};", self.cq(l.w), l.dash, l.color);
            }
            match prst {
                "ellipse" => st.push_str("border-radius:50%;"),
                "roundRect" => {
                    let adj = sppr
                        .and_then(|s| s.child("prstGeom"))
                        .and_then(|g| g.child("avLst"))
                        .and_then(|a| a.child("gd"))
                        .and_then(|g| g.attr("fmla"))
                        .and_then(|f| f.strip_prefix("val "))
                        .and_then(|v| num(Some(v)))
                        .map_or(0.16667, |v| (v / 100000.0).clamp(0.0, 0.5));
                    let _ = write!(st, "border-radius:{};", self.cq(xf.w.min(xf.h) * adj));
                }
                _ => {}
            }
        }
        if svg && (xf.flip_h || xf.flip_v) {
            let _ = write!(
                st,
                "{}",
                self.flip_transform(&xf, if xf.rot.rem_euclid(360.0) != 0.0 { Some(xf.rot) } else { None })
            );
        }
        let _ = write!(out, "<div class=\"pptx-sp\" style=\"{}\">{}{}</div>", esc(&st), inner, text);
    }

    /// `transform` for a flipped SVG shape (text lives in a sibling that is not flipped, so the
    /// whole box is only flipped when it carries no text rotation issue; rotation is kept).
    fn flip_transform(&self, x: &Xfrm, rot: Option<f64>) -> String {
        let mut t = String::new();
        if let Some(r) = rot {
            let _ = write!(t, "rotate({:.2}deg) ", r.rem_euclid(360.0));
        }
        let _ = write!(t, "scale({},{})", if x.flip_h { -1 } else { 1 }, if x.flip_v { -1 } else { 1 });
        // Replaces the plain rotate emitted by box_style (later declaration wins).
        format!("transform:{t};")
    }

    fn svg_shape(&self, cust: Option<&El>, prst: &str, fill: Option<&FillCss>, line: Option<&Line>) -> String {
        let fill_c = fill.and_then(|f| f.solid.clone()).unwrap_or_else(|| "none".into());
        let mut style = format!("fill:{fill_c};");
        match line {
            Some(l) => {
                let _ = write!(style, "stroke:{};stroke-width:{};", l.color, self.cq(l.w));
                match l.dash {
                    "dashed" => {
                        let _ = write!(style, "stroke-dasharray:{} {};", self.cq(l.w * 4.0), self.cq(l.w * 3.0));
                    }
                    "dotted" => {
                        let _ = write!(style, "stroke-dasharray:{} {};", self.cq(l.w), self.cq(l.w * 2.0));
                    }
                    _ => {}
                }
            }
            None => style.push_str("stroke:none;"),
        }
        let (vb, body) = if let Some(c) = cust {
            let mut d = String::new();
            let (mut vw, mut vh) = (100.0, 100.0);
            for path in c.child("pathLst").into_iter().flat_map(|l| l.children("path")).take(32) {
                vw = num(path.attr("w")).filter(|v| *v > 0.0).unwrap_or(vw);
                vh = num(path.attr("h")).filter(|v| *v > 0.0).unwrap_or(vh);
                let pt = |p: &El| -> Option<String> {
                    Some(format!("{} {}", num(p.attr("x"))?, num(p.attr("y"))?))
                };
                for cmd in path.els().take(4000) {
                    let pts: Vec<String> = cmd.children("pt").filter_map(pt).collect();
                    match (cmd.name.as_str(), pts.len()) {
                        ("moveTo", 1) => { let _ = write!(d, "M{} ", pts[0]); }
                        ("lnTo", 1) => { let _ = write!(d, "L{} ", pts[0]); }
                        ("cubicBezTo", 3) => { let _ = write!(d, "C{} {} {} ", pts[0], pts[1], pts[2]); }
                        ("quadBezTo", 2) => { let _ = write!(d, "Q{} {} ", pts[0], pts[1]); }
                        ("close", _) => d.push_str("Z "),
                        _ => {}
                    }
                }
            }
            (format!("0 0 {vw} {vh}"), format!("<path d=\"{d}\" vector-effect=\"non-scaling-stroke\" style=\"{}\"/>", esc(&style)))
        } else {
            let pts = preset_points(prst).unwrap_or("0,0 100,0 100,100 0,100");
            ("0 0 100 100".to_string(), format!("<polygon points=\"{pts}\" vector-effect=\"non-scaling-stroke\" style=\"{}\"/>", esc(&style)))
        };
        format!("<svg class=\"pptx-svg\" viewBox=\"{vb}\" preserveAspectRatio=\"none\">{body}</svg>")
    }

    fn line_shape(&mut self, xf: &Xfrm, line: Option<&Line>, out: &mut String) {
        let Some(l) = line else { return };
        // Give zero-extent lines a box of one line width so the SVG has a size.
        let bw = xf.w.max(l.w);
        let bh = xf.h.max(l.w);
        let b = Xfrm { x: xf.x - (bw - xf.w) / 2.0, y: xf.y - (bh - xf.h) / 2.0, w: bw, h: bh, ..*xf };
        let (x1, x2) = if xf.w == 0.0 { (50, 50) } else if xf.flip_h { (100, 0) } else { (0, 100) };
        let (y1, y2) = if xf.h == 0.0 { (50, 50) } else if xf.flip_v { (100, 0) } else { (0, 100) };
        let mut style = format!("stroke:{};stroke-width:{};fill:none;", l.color, self.cq(l.w));
        match l.dash {
            "dashed" => { let _ = write!(style, "stroke-dasharray:{} {};", self.cq(l.w * 4.0), self.cq(l.w * 3.0)); }
            "dotted" => { let _ = write!(style, "stroke-dasharray:{} {};", self.cq(l.w), self.cq(l.w * 2.0)); }
            _ => {}
        }
        self.count += 1;
        let _ = write!(
            out,
            "<div class=\"pptx-sp\" style=\"{}\"><svg class=\"pptx-svg\" viewBox=\"0 0 100 100\" preserveAspectRatio=\"none\"><line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\" vector-effect=\"non-scaling-stroke\" style=\"{}\"/></svg></div>",
            esc(&self.box_style(&b)),
            esc(&style)
        );
    }

    fn connector(&mut self, e: &El, tf: Tf, out: &mut String) {
        let sppr = e.child("spPr");
        let Some(x) = read_xfrm(sppr.and_then(|s| s.child("xfrm"))) else { return };
        let line = self.line_of(sppr, e.child("style"));
        self.line_shape(&tf.apply(x), line.as_ref(), out);
    }

    // ---- pictures

    fn pic(&mut self, e: &El, tf: Tf, out: &mut String) {
        let sppr = e.child("spPr");
        let Some(x) = read_xfrm(sppr.and_then(|s| s.child("xfrm"))) else { return };
        let xf = tf.apply(x);
        let Some(rid) = e.child("blipFill").and_then(|b| b.child("blip")).and_then(|b| b.attr("embed")) else { return };
        let Some(url) = self.image_url(rid) else { return };
        self.count += 1;
        let src = e.child("blipFill").and_then(|b| b.child("srcRect"));
        let crop = |k: &str| num(src.and_then(|s| s.attr(k))).map_or(0.0, |v| (v / 100000.0).clamp(0.0, 0.95));
        let (l, t, r, b) = (crop("l"), crop("t"), crop("r"), crop("b"));
        let (vw, vh) = ((1.0 - l - r).max(0.05), (1.0 - t - b).max(0.05));
        let alt = e
            .child("nvPicPr")
            .and_then(|n| n.child("cNvPr"))
            .and_then(|c| c.attr("descr"))
            .unwrap_or("");
        let mut st = self.box_style(&xf);
        if xf.flip_h || xf.flip_v {
            st.push_str(&self.flip_transform(&xf, if xf.rot.rem_euclid(360.0) != 0.0 { Some(xf.rot) } else { None }));
        }
        if sppr.and_then(|s| s.child("prstGeom")).and_then(|g| g.attr("prst")) == Some("ellipse") {
            st.push_str("border-radius:50%;");
        }
        if let Some(l) = self.line_of(sppr, None) {
            let _ = write!(st, "border:{} {} {};", self.cq(l.w), l.dash, l.color);
        }
        let _ = write!(
            out,
            "<div class=\"pptx-sp pptx-pic\" style=\"{}\"><img src=\"{}\" alt=\"{}\" draggable=\"false\" style=\"left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%\"></div>",
            esc(&st),
            esc(&url),
            esc(alt),
            -l / vw * 100.0,
            -t / vh * 100.0,
            100.0 / vw,
            100.0 / vh
        );
    }

    // ---- graphic frames (tables)

    fn frame(&mut self, e: &El, tf: Tf, out: &mut String) {
        let Some(x) = read_xfrm(e.child("xfrm")) else { return };
        let xf = tf.apply(x);
        let data = e.child("graphic").and_then(|g| g.child("graphicData"));
        if let Some(tbl) = data.and_then(|d| d.child("tbl")) {
            self.count += 1;
            self.table(tbl, &xf, out);
        } else if data.is_some() {
            let uri = data.and_then(|d| d.attr("uri")).unwrap_or("");
            let what = if uri.contains("chart") { "Chart" } else if uri.contains("diagram") { "Diagram" } else { "Object" };
            self.count += 1;
            let _ = write!(out, "<div class=\"pptx-sp pptx-unsupported\" style=\"{}\">{what} (not shown)</div>", esc(&self.box_style(&xf)));
        }
    }

    fn table(&mut self, tbl: &El, xf: &Xfrm, out: &mut String) {
        let cols: Vec<f64> = tbl
            .child("tblGrid")
            .into_iter()
            .flat_map(|g| g.children("gridCol"))
            .map(|c| num(c.attr("w")).unwrap_or(0.0).max(0.0))
            .take(200)
            .collect();
        let total: f64 = cols.iter().sum();
        if cols.is_empty() || total <= 0.0 {
            return;
        }
        let pr = tbl.child("tblPr");
        let first_row = pr.and_then(|p| flag(p.attr("firstRow"))).unwrap_or(false);
        let band_row = pr.and_then(|p| flag(p.attr("bandRow"))).unwrap_or(false);
        let styled = pr.and_then(|p| p.child("tableStyleId")).is_some();
        let cc = self.cc();
        let accent = cc.scheme("accent1");
        let tint = |c: Rgba, t: f64| Rgba { r: c.r * t + 255.0 * (1.0 - t), g: c.g * t + 255.0 * (1.0 - t), b: c.b * t + 255.0 * (1.0 - t), a: 1.0 };
        let white = Rgba::rgb(255.0, 255.0, 255.0).css();

        let st = format!("left:{:.3}%;top:{:.3}%;width:{:.3}%;", xf.x / self.w * 100.0, xf.y / self.h * 100.0, total / self.w * 100.0);
        let _ = write!(out, "<table class=\"pptx-sp pptx-tbl\" style=\"{}\"><colgroup>", esc(&st));
        for c in &cols {
            let _ = write!(out, "<col style=\"width:{:.3}%\">", c / total * 100.0);
        }
        out.push_str("</colgroup><tbody>");
        let mut data_row = 0usize;
        for (ri, tr) in tbl.children("tr").take(500).enumerate() {
            let rh = num(tr.attr("h")).unwrap_or(0.0).max(0.0);
            let _ = write!(out, "<tr style=\"height:{}\">", self.cq(rh));
            let header = first_row && ri == 0;
            if !header {
                data_row += 1;
            }
            for tc in tr.children("tc").take(200) {
                if flag(tc.attr("hMerge")).unwrap_or(false) || flag(tc.attr("vMerge")).unwrap_or(false) {
                    continue;
                }
                let mut attrs = String::new();
                if let Some(n) = num(tc.attr("gridSpan")).filter(|n| *n > 1.0 && *n <= 200.0) {
                    let _ = write!(attrs, " colspan=\"{}\"", n as u32);
                }
                if let Some(n) = num(tc.attr("rowSpan")).filter(|n| *n > 1.0 && *n <= 500.0) {
                    let _ = write!(attrs, " rowspan=\"{}\"", n as u32);
                }
                let tcpr = tc.child("tcPr");
                let mut cs = String::new();
                let mut default_rpr = Lvl::default();
                // Cell fill: explicit, else the built-in table style look.
                let explicit = tcpr.and_then(|p| self.fill_of(p, None));
                match explicit {
                    Some(Fill::Css(f)) => {
                        let _ = write!(cs, "background:{};", f.bg);
                    }
                    Some(Fill::None) => {}
                    None if styled => {
                        if let Some(a) = accent {
                            if header {
                                let _ = write!(cs, "background:{};", a.css());
                                default_rpr.rpr.color = Some(white.clone());
                                default_rpr.rpr.b = Some(true);
                            } else if band_row && data_row % 2 == 1 {
                                let _ = write!(cs, "background:{};", tint(a, 0.4).css());
                            } else {
                                let _ = write!(cs, "background:{};", tint(a, 0.2).css());
                            }
                        }
                    }
                    None => {}
                }
                // Borders.
                for (side, key) in [("left", "lnL"), ("right", "lnR"), ("top", "lnT"), ("bottom", "lnB")] {
                    let ln = tcpr.and_then(|p| p.child(key));
                    let spec = ln.and_then(|l| {
                        if l.child("noFill").is_some() {
                            return None;
                        }
                        let c = l.child("solidFill").and_then(|f| cc.first_color(f, None))?.css();
                        Some(Line { color: c, w: num(l.attr("w")).unwrap_or(12700.0).clamp(3175.0, 1.0e6), dash: "solid" })
                    });
                    match (spec, ln.is_some(), styled) {
                        (Some(l), _, _) => {
                            let _ = write!(cs, "border-{side}:{} solid {};", self.cq(l.w), l.color);
                        }
                        (None, true, _) => {}
                        (None, false, true) => {
                            let _ = write!(cs, "border-{side}:{} solid {white};", self.cq(12700.0));
                        }
                        (None, false, false) => {
                            let _ = write!(cs, "border-{side}:{} solid #d0d0d0;", self.cq(9525.0));
                        }
                    }
                }
                let mar = |k: &str, d: f64| self.cq(tcpr.and_then(|p| num(p.attr(k))).unwrap_or(d).max(0.0));
                let _ = write!(
                    cs,
                    "padding:{} {} {} {};vertical-align:{};",
                    mar("marT", 45720.0),
                    mar("marR", 91440.0),
                    mar("marB", 45720.0),
                    mar("marL", 91440.0),
                    match tcpr.and_then(|p| p.attr("anchor")) {
                        Some("ctr") => "middle",
                        Some("b") => "bottom",
                        _ => "top",
                    }
                );
                let _ = write!(out, "<td{attrs} style=\"{}\">", esc(&cs));
                if let Some(tb) = tc.child("txBody") {
                    let m = self.m;
                    let base = &m.pres;
                    let lst = self.cc().lvls(tb.child("lstStyle"));
                    let over = vec![default_rpr.clone(); 9];
                    let srcs: [&[Lvl]; 3] = [base, &over, &lst];
                    let tx1 = self.tx1.clone();
                    self.paragraphs(tb, &srcs, &tx1, 1.0, out);
                }
                out.push_str("</td>");
            }
            out.push_str("</tr>");
        }
        out.push_str("</tbody></table>");
    }

    // ---- text

    fn text_shape(&mut self, tb: &El, inh: Option<&Inh<'a>>, style: Option<&El>, out: &mut String) {
        let m = self.m;
        let mut body_prs: Vec<&El> = Vec::new();
        body_prs.extend(tb.child("bodyPr"));
        if let Some(i) = inh {
            body_prs.extend(i.body_prs.iter().rev().copied());
        }
        let attr = |k: &str| body_prs.iter().find_map(|b| b.attr(k));
        let ins = |k: &str, d: f64| num(attr(k)).unwrap_or(d).max(0.0);
        let scale = body_prs
            .iter()
            .find_map(|b| b.child("normAutofit"))
            .and_then(|n| num(n.attr("fontScale")))
            .map_or(1.0, |v| (v / 100000.0).clamp(0.1, 1.0));
        let anchor = match attr("anchor") {
            Some("ctr") => "center",
            Some("b") => "flex-end",
            _ => "flex-start",
        };
        let nowrap = attr("wrap") == Some("none");

        // Style chain: presentation defaults → master text style → master/layout placeholder lists → own list.
        let own = m.cc.lvls(tb.child("lstStyle"));
        let layers: Vec<Vec<Lvl>> = inh.map(|i| i.lsts.iter().map(|l| m.cc.lvls(Some(l))).collect()).unwrap_or_default();
        let mut srcs: Vec<&[Lvl]> = vec![&m.pres];
        if let Some(i) = inh {
            srcs.push(match i.ty {
                "title" => &m.title,
                "body" => &m.body,
                _ => &m.other,
            });
        }
        srcs.extend(layers.iter().map(|v| v.as_slice()));
        srcs.push(&own);

        let font_ref = self.style_color(style, "fontRef").map(|(_, c)| c.css());
        let base_color = font_ref.unwrap_or_else(|| self.tx1.clone());

        let mut paras = String::new();
        if !self.paragraphs(tb, &srcs, &base_color, scale, &mut paras) {
            return;
        }
        let mut st = format!(
            "padding:{} {} {} {};justify-content:{anchor};",
            self.cq(ins("tIns", 45720.0)),
            self.cq(ins("rIns", 91440.0)),
            self.cq(ins("bIns", 45720.0)),
            self.cq(ins("lIns", 91440.0)),
        );
        if nowrap {
            st.push_str("white-space:pre;");
        }
        let _ = write!(out, "<div class=\"pptx-tx\" style=\"{}\">{paras}</div>", esc(&st));
    }

    /// Paragraphs of a text body. Returns whether any run had text.
    fn paragraphs(&mut self, tb: &El, srcs: &[&[Lvl]], base_color: &str, scale: f64, out: &mut String) -> bool {
        let mut nums: [Option<u32>; 9] = [None; 9];
        let mut any = false;
        for p in tb.children("p").take(2000) {
            any |= self.paragraph(p, srcs, base_color, scale, &mut nums, out);
        }
        any
    }

    fn paragraph(&mut self, p: &El, srcs: &[&[Lvl]], base_color: &str, scale: f64, nums: &mut [Option<u32>; 9], out: &mut String) -> bool {
        let cc = self.cc();
        let ppr = p.child("pPr");
        let lvl = num(ppr.and_then(|e| e.attr("lvl"))).map_or(0, |v| v.clamp(0.0, 8.0) as usize);
        let mut eff = Lvl::default();
        for s in srcs {
            if let Some(l) = s.get(lvl) {
                eff.merge(l);
            }
        }
        if let Some(pp) = ppr {
            eff.merge(&cc.lvl(pp));
        }

        struct Run {
            text: String,
            br: bool,
            rpr: RPr,
            href: Option<String>,
        }
        let mut runs: Vec<Run> = Vec::new();
        for r in p.els() {
            match r.name.as_str() {
                "r" | "fld" => {
                    let text = r.child("t").map(|t| t.text()).unwrap_or_default();
                    let rp = r.child("rPr");
                    let mut rpr = eff.rpr.clone();
                    rpr.merge(&cc.rpr(rp));
                    let href = rp
                        .and_then(|e| e.child("hlinkClick"))
                        .and_then(|h| h.attr("id"))
                        .and_then(|id| self.rels.get(id))
                        .filter(|r| r.external)
                        .map(|r| r.target.clone())
                        .filter(|t| {
                            let l = t.to_ascii_lowercase();
                            l.starts_with("http://") || l.starts_with("https://") || l.starts_with("mailto:")
                        });
                    runs.push(Run { text, br: false, rpr, href });
                }
                "br" => runs.push(Run { text: String::new(), br: true, rpr: eff.rpr.clone(), href: None }),
                _ => {}
            }
        }
        let has_text = runs.iter().any(|r| !r.text.is_empty());

        // Auto-number bookkeeping (deeper levels restart after a shallower paragraph).
        for n in nums.iter_mut().skip(lvl + 1) {
            *n = None;
        }
        let mut marker: Option<String> = None;
        if has_text {
            match &eff.bullet {
                Some(Bullet::Char(c)) => {
                    nums[lvl] = None;
                    marker = Some(c.clone());
                }
                Some(Bullet::Auto(ty, start)) => {
                    let n = nums[lvl].map_or(*start, |v| v + 1);
                    nums[lvl] = Some(n);
                    let (fmt, pre, post) = match ty.as_str() {
                        t if t.starts_with("alphaLc") => ("lowerLetter", "", suffix(t)),
                        t if t.starts_with("alphaUc") => ("upperLetter", "", suffix(t)),
                        t if t.starts_with("romanLc") => ("lowerRoman", "", suffix(t)),
                        t if t.starts_with("romanUc") => ("upperRoman", "", suffix(t)),
                        t => ("decimal", if t.ends_with("ParenBoth") { "(" } else { "" }, suffix(t)),
                    };
                    marker = Some(format!("{pre}{}{post}", format_num(n, fmt)));
                }
                _ => nums[lvl] = None,
            }
        } else {
            nums[lvl] = None;
        }

        let base_sz = runs.iter().find(|r| !r.br).and_then(|r| r.rpr.sz).or(eff.rpr.sz).unwrap_or(18.0);
        let end_sz = cc.rpr(p.child("endParaRPr")).sz;
        let psz = if has_text { base_sz } else { end_sz.unwrap_or(base_sz) } * scale;

        let mut st = String::new();
        let _ = write!(st, "font-size:{};", self.pt_cq(psz));
        if let Some(a) = eff.algn {
            let _ = write!(st, "text-align:{a};");
        }
        let col = eff.rpr.color.as_deref().unwrap_or(base_color);
        let _ = write!(st, "color:{col};");
        let ls = match eff.line {
            Some(Spc::Pct(v)) if v > 0.0 => format!("{:.3}", v * 1.2),
            Some(Spc::Pts(v)) if v > 0.0 => self.pt_cq(v),
            _ => "1.2".to_string(),
        };
        let _ = write!(st, "line-height:{ls};");
        let spc = |s: Option<Spc>| match s {
            Some(Spc::Pct(v)) => Some(format!("{:.3}em", v * 1.2)),
            Some(Spc::Pts(v)) => Some(self.pt_cq(v * scale)),
            None => None,
        };
        if let Some(v) = spc(eff.bef) {
            let _ = write!(st, "margin-top:{v};");
        }
        if let Some(v) = spc(eff.aft) {
            let _ = write!(st, "margin-bottom:{v};");
        }
        let (mar, ind) = (eff.mar_l.unwrap_or(0.0), eff.indent.unwrap_or(0.0));
        if marker.is_some() {
            if mar > 0.0 {
                let _ = write!(st, "padding-left:{};", self.cq(mar));
            }
            if ind != 0.0 {
                let _ = write!(st, "text-indent:{};", self.cq(ind));
            }
        } else if mar > 0.0 {
            let _ = write!(st, "padding-left:{};", self.cq(mar));
        }
        let _ = write!(out, "<p style=\"{}\">", esc(&st));

        if let Some(m) = &marker {
            let mut bs = String::from("text-indent:0;");
            if ind < 0.0 {
                let _ = write!(bs, "min-width:{};", self.cq(-ind));
            } else {
                bs.push_str("margin-right:0.3em;");
            }
            if let Some(c) = &eff.bu_color {
                let _ = write!(bs, "color:{c};");
            }
            let _ = write!(out, "<span class=\"pptx-bu\" style=\"{}\">{}</span>", esc(&bs), esc(m));
        }
        if runs.is_empty() || !has_text && runs.iter().all(|r| !r.br) {
            out.push_str("<br>");
        }
        for r in &runs {
            if r.br {
                out.push_str("<br>");
                continue;
            }
            if r.text.is_empty() {
                continue;
            }
            let mut rs = String::new();
            let rp = &r.rpr;
            let sz = rp.sz.unwrap_or(18.0) * scale;
            let sup = rp.baseline.unwrap_or(0.0);
            if (sz - psz).abs() > 1e-6 || sup != 0.0 {
                let _ = write!(rs, "font-size:{};", self.pt_cq(if sup != 0.0 { sz * 0.7 } else { sz }));
            }
            if let Some(c) = &rp.color {
                if c != col {
                    let _ = write!(rs, "color:{c};");
                }
            }
            if let Some(f) = &rp.font {
                let _ = write!(rs, "font-family:{};", font_family(f));
            }
            if rp.b == Some(true) {
                rs.push_str("font-weight:bold;");
            }
            if rp.i == Some(true) {
                rs.push_str("font-style:italic;");
            }
            let mut deco = Vec::new();
            if rp.u == Some(true) || r.href.is_some() {
                deco.push("underline");
            }
            if rp.strike == Some(true) {
                deco.push("line-through");
            }
            if !deco.is_empty() {
                let _ = write!(rs, "text-decoration:{};", deco.join(" "));
            }
            if sup > 0.0 {
                rs.push_str("vertical-align:super;");
            } else if sup < 0.0 {
                rs.push_str("vertical-align:sub;");
            }
            if rp.cap == Some(true) {
                rs.push_str("text-transform:uppercase;");
            }
            let body = esc(&r.text);
            match &r.href {
                Some(h) => {
                    let _ = write!(out, "<a href=\"{}\" style=\"{}\">{body}</a>", esc(h), esc(&rs));
                }
                None if rs.is_empty() => out.push_str(&body),
                None => {
                    let _ = write!(out, "<span style=\"{}\">{body}</span>", esc(&rs));
                }
            }
        }
        out.push_str("</p>");
        has_text
    }
}

fn suffix(ty: &str) -> &'static str {
    if ty.ends_with("ParenR") || ty.ends_with("ParenBoth") {
        ")"
    } else if ty.ends_with("Period") {
        "."
    } else {
        ""
    }
}

// ------------------------------------------------------------------ entry point

/// Render a .pptx to one HTML fragment per slide.
/// `notefile_base` is the notefile URL prefix (ending in `/`); images are served under
/// `<base>__docx/<token>/`.
pub fn render(path: &Path, token: &str, notefile_base: &str) -> Result<Rendered, String> {
    let f = File::open(path).map_err(|e| format!("Cannot open presentation: {e}"))?;
    let zip = ZipArchive::new(f).map_err(|e| format!("Not a valid .pptx file: {e}"))?;
    let names: HashSet<String> = zip.file_names().flatten().map(String::from).collect();
    let mut pkg = Pkg { zip };
    let pres = pkg.part("ppt/presentation.xml").ok_or("This file has no presentation part (ppt/presentation.xml).")?;
    let pres_rels = pkg.rels("ppt/presentation.xml");
    let pres_el = pres.child("presentation").ok_or("The presentation part is empty.")?;
    let sz = pres_el.child("sldSz");
    let dim = |k: &str, d: f64| num(sz.and_then(|s| s.attr(k))).filter(|v| *v >= 1000.0 && *v <= 5.0e8).unwrap_or(d);
    let (w, h) = (dim("cx", 9144000.0), dim("cy", 6858000.0));

    let slide_parts: Vec<String> = pres_el
        .child("sldIdLst")
        .into_iter()
        .flat_map(|l| l.children("sldId"))
        .filter_map(|s| s.attr_all("id").find_map(|id| pres_rels.get(id)).filter(|r| !r.external))
        .map(|r| r.target.clone())
        .take(MAX_SLIDES)
        .collect();
    if slide_parts.is_empty() {
        return Err("This presentation has no slides.".into());
    }

    let mut masters: HashMap<String, Option<MasterPart>> = HashMap::new();
    let mut layouts: HashMap<String, Option<LayoutPart>> = HashMap::new();
    let mut media: HashSet<String> = HashSet::new();
    let media_base = format!("{notefile_base}__docx/{token}/");
    let mut slides = Vec::with_capacity(slide_parts.len());
    let fallback = {
        let cc = ColorCtx::new(Theme::parse(None), None);
        MasterPart { root: El::default(), rels: Rels::new(), pres: cc.lvls(None), title: cc.lvls(None), body: cc.lvls(None), other: cc.lvls(None), cc }
    };
    let empty_rels = Rels::new();

    for sname in &slide_parts {
        let Some(sroot) = pkg.part(sname) else {
            slides.push(String::from("<div class=\"pptx-slide pptx-broken\">This slide could not be read.</div>"));
            continue;
        };
        let srels = pkg.rels(sname);
        let lname = rel_to(&srels, "ppt/slideLayouts/").cloned();
        if let Some(l) = &lname {
            if !layouts.contains_key(l) {
                let lp = pkg.part(l).map(|root| {
                    let rels = pkg.rels(l);
                    let master = rel_to(&rels, "ppt/slideMasters/").cloned();
                    LayoutPart { root, rels, master }
                });
                layouts.insert(l.clone(), lp);
            }
        }
        let layout = lname.as_ref().and_then(|l| layouts.get(l)).and_then(|l| l.as_ref());
        let mname = layout.and_then(|l| l.master.clone()).or_else(|| rel_to(&pres_rels, "ppt/slideMasters/").cloned());
        if let Some(m) = &mname {
            if !masters.contains_key(m) {
                let mp = load_master(&mut pkg, m, pres_el.child("defaultTextStyle"));
                masters.insert(m.clone(), mp);
            }
        }
        let master = mname.as_ref().and_then(|m| masters.get(m)).and_then(|m| m.as_ref());
        let mp = master.unwrap_or(&fallback);

        let tx1 = mp.cc.scheme("tx1").map_or_else(|| "#000000".to_string(), |c| c.css());
        let mut r = R {
            w,
            h,
            m: mp,
            layout_tree: layout.and_then(|l| tree_of(&l.root, "sldLayout")),
            master_tree: master.and_then(|m| tree_of(&m.root, "sldMaster")),
            rels: &srels,
            names: &names,
            media_base: &media_base,
            media: &mut media,
            inherit: true,
            count: 0,
            tx1: tx1.clone(),
        };
        let bg = r
            .background(&sroot, "sld")
            .or_else(|| {
                r.rels = layout.map_or(&empty_rels, |l| &l.rels);
                layout.and_then(|l| r.background(&l.root, "sldLayout"))
            })
            .or_else(|| {
                r.rels = master.map_or(&empty_rels, |m| &m.rels);
                master.and_then(|m| r.background(&m.root, "sldMaster"))
            })
            .unwrap_or_else(|| "#ffffff".to_string());

        let mut html = String::new();
        let _ = write!(
            html,
            "<div class=\"pptx-slide\" style=\"aspect-ratio:{} / {};background:{};color:{}\">",
            w.round() as i64,
            h.round() as i64,
            esc(&bg),
            esc(&tx1)
        );
        let slide_el = sroot.child("sld");
        let show_master = slide_el.and_then(|s| s.attr("showMasterSp")) != Some("0");
        let layout_shows_master = layout.and_then(|l| l.root.child("sldLayout")).and_then(|l| l.attr("showMasterSp")) != Some("0");
        r.inherit = false;
        if show_master && layout_shows_master {
            if let Some(t) = r.master_tree {
                r.rels = master.map_or(&empty_rels, |m| &m.rels);
                r.tree(t, Tf::ID, &mut html, 0);
            }
        }
        if show_master {
            if let Some(t) = r.layout_tree {
                r.rels = layout.map_or(&empty_rels, |l| &l.rels);
                r.tree(t, Tf::ID, &mut html, 0);
            }
        }
        r.inherit = true;
        r.rels = &srels;
        if let Some(t) = tree_of(&sroot, "sld") {
            r.tree(t, Tf::ID, &mut html, 0);
        }
        html.push_str("</div>");
        slides.push(html);
    }

    Ok(Rendered {
        preview: PptxPreview {
            slide_count: slides.len(),
            width: w.round() as i64,
            height: h.round() as i64,
            slides,
            token: token.to_string(),
        },
        media,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    const REL_NS: &str = r#"xmlns="http://schemas.openxmlformats.org/package/2006/relationships""#;

    fn build(parts: &[(String, String)], bin: &[(&str, &[u8])]) -> std::path::PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("notedeck_pptx_tests");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(format!("t{}-{}.pptx", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (n, c) in parts {
            z.start_file(n.as_str(), opts).unwrap();
            z.write_all(c.as_bytes()).unwrap();
        }
        for (n, c) in bin {
            z.start_file(*n, opts).unwrap();
            z.write_all(c).unwrap();
        }
        z.finish().unwrap();
        p
    }

    fn rels(items: &[(&str, &str, bool)]) -> String {
        let mut s = format!("<Relationships {REL_NS}>");
        for (id, target, ext) in items {
            let mode = if *ext { r#" TargetMode="External""# } else { "" };
            let _ = write!(s, r#"<Relationship Id="{id}" Type="t" Target="{target}"{mode}/>"#);
        }
        s + "</Relationships>"
    }

    fn sld(shapes: &str) -> String {
        format!(r#"<p:sld {NS}><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld></p:sld>"#)
    }

    fn textbox(x: i64, y: i64, cx: i64, cy: i64, body: &str) -> String {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/>{body}</p:txBody></p:sp>"#
        )
    }

    /// A deck with the given slides (name, xml, rels) in the given presentation order of ids.
    fn deck(slides: &[(&str, String, String)], order: &[usize], extra: Vec<(String, String)>, size: (i64, i64)) -> std::path::PathBuf {
        let ids: String = order.iter().map(|i| format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, 10 + i)).collect();
        let pres = format!(r#"<p:presentation {NS}><p:sldIdLst>{ids}</p:sldIdLst><p:sldSz cx="{}" cy="{}"/></p:presentation>"#, size.0, size.1);
        let pr: Vec<(String, String, bool)> = (0..slides.len()).map(|i| (format!("rId{}", 10 + i), format!("slides/{}.xml", slides[i].0), false)).collect();
        let pr_refs: Vec<(&str, &str, bool)> = pr.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), *c)).collect();
        let mut parts = vec![
            ("ppt/presentation.xml".to_string(), pres),
            ("ppt/_rels/presentation.xml.rels".to_string(), rels(&pr_refs)),
        ];
        for (n, xml, r) in slides {
            parts.push((format!("ppt/slides/{n}.xml"), xml.clone()));
            if !r.is_empty() {
                parts.push((format!("ppt/slides/_rels/{n}.xml.rels"), r.clone()));
            }
        }
        parts.extend(extra);
        build(&parts, &[])
    }

    fn one(shapes: &str) -> String {
        let p = deck(&[("slide1", sld(shapes), String::new())], &[0], vec![], (9144000, 6858000));
        render(&p, "pptx-1", "notefile://localhost/").unwrap().preview.slides.remove(0)
    }

    #[test]
    fn slide_order_follows_sldidlst_and_size_is_reported() {
        let mk = |t: &str| sld(&textbox(0, 0, 100, 100, &format!("<a:p><a:r><a:t>{t}</a:t></a:r></a:p>")));
        let p = deck(
            &[("slide1", mk("first"), String::new()), ("slide2", mk("second"), String::new()), ("slide3", mk("third"), String::new())],
            &[2, 0, 1],
            vec![],
            (12192000, 6858000),
        );
        let r = render(&p, "pptx-1", "notefile://localhost/").unwrap();
        let pv = &r.preview;
        assert_eq!((pv.slide_count, pv.width, pv.height), (3, 12192000, 6858000));
        assert!(pv.slides[0].contains("third") && pv.slides[1].contains("first") && pv.slides[2].contains("second"));
        assert!(pv.slides[0].contains("aspect-ratio:12192000 / 6858000"), "{}", pv.slides[0]);
        assert_eq!(pv.token, "pptx-1");
    }

    #[test]
    fn positions_sizes_and_run_formatting() {
        let h = one(&textbox(
            914400,
            685800,
            4572000,
            1371600,
            r#"<a:p><a:pPr algn="ctr"/><a:r><a:rPr sz="2400" b="1" i="1" u="sng"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:rPr><a:t>Hi</a:t></a:r></a:p>"#,
        ));
        assert!(h.contains("left:10.000%;top:10.000%;width:50.000%;height:20.000%;"), "{h}");
        // 24pt on a 9144000 EMU wide slide: 24*12700/9144000*100 cqw.
        assert!(h.contains("font-size:3.333cqw"), "{h}");
        assert!(h.contains("color:#ff0000"));
        assert!(h.contains("font-weight:bold;") && h.contains("font-style:italic;") && h.contains("text-decoration:underline;"));
        assert!(h.contains("text-align:center;"));
    }

    #[test]
    fn text_is_escaped_and_bad_values_are_dropped() {
        let h = one(&textbox(
            0,
            0,
            100,
            100,
            r#"<a:p><a:r><a:rPr><a:solidFill><a:srgbClr val="red;x:expression(1)"/></a:solidFill><a:latin typeface="Arial'};}body{x:y"/></a:rPr><a:t>&lt;script&gt;alert(1)&lt;/script&gt; &amp; "q"</a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rBad"/></a:rPr><a:t>bad</a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rOk"/></a:rPr><a:t>ok</a:t></a:r></a:p>"#,
        ));
        let p = deck(
            &[(
                "slide1",
                sld(&textbox(0, 0, 100, 100, r#"<a:p><a:r><a:rPr><a:solidFill><a:srgbClr val="red;x:expression(1)"/></a:solidFill><a:latin typeface="Arial'};}body{x:y"/></a:rPr><a:t>&lt;script&gt;alert(1)&lt;/script&gt; &amp; "q"</a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rBad"/></a:rPr><a:t>bad</a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rOk"/></a:rPr><a:t>ok</a:t></a:r></a:p>"#)),
                rels(&[("rBad", "javascript:alert(1)", true), ("rOk", "https://example.org/a?b=1&c=2", true)]),
            )],
            &[0],
            vec![],
            (9144000, 6858000),
        );
        let h2 = render(&p, "pptx-1", "notefile://localhost/").unwrap().preview.slides.remove(0);
        for html in [&h, &h2] {
            assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;q&quot;"), "{html}");
            assert!(!html.contains("<script"));
            assert!(!html.contains("expression"), "bad colour dropped: {html}");
            assert!(!html.contains("body{"), "bad font dropped: {html}");
        }
        assert!(!h2.contains("javascript"), "{h2}");
        assert!(h2.contains(r#"<a href="https://example.org/a?b=1&amp;c=2""#), "{h2}");
    }

    #[test]
    fn placeholders_inherit_position_and_text_style_from_layout_and_master() {
        let master = format!(
            r#"<p:sldMaster {NS}><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="274638"/><a:ext cx="8229600" cy="1143000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr anchor="ctr"/><a:lstStyle/><a:p><a:r><a:t>master title</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1"/><p:txStyles><p:titleStyle><a:lvl1pPr algn="ctr"><a:defRPr sz="4400"><a:solidFill><a:schemeClr val="tx2"/></a:solidFill></a:defRPr></a:lvl1pPr></p:titleStyle><p:bodyStyle><a:lvl1pPr marL="342900" indent="-342900"><a:buChar char="&#8226;"/><a:defRPr sz="3200"/></a:lvl1pPr></p:bodyStyle></p:txStyles></p:sldMaster>"#
        );
        let layout = format!(
            r#"<p:sldLayout {NS}><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Body"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="914400" y="1828800"/><a:ext cx="4572000" cy="2743200"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>layout prompt</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Deco"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="ellipse"/><a:solidFill><a:srgbClr val="00FF00"/></a:solidFill></p:spPr></p:sp></p:spTree></p:cSld></p:sldLayout>"#
        );
        let theme = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:themeElements><a:clrScheme name="x"><a:dk1><a:srgbClr val="111111"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="123456"/></a:dk2><a:lt2><a:srgbClr val="EEEEEE"/></a:lt2></a:clrScheme><a:fontScheme name="f"><a:majorFont><a:latin typeface="Georgia"/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/></a:minorFont></a:fontScheme></a:themeElements></a:theme>"#;
        let slide = sld(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="T"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>My title</a:t></a:r></a:p></p:txBody></p:sp>
               <p:sp><p:nvSpPr><p:cNvPr id="3" name="B"/><p:cNvSpPr/><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>point one</a:t></a:r></a:p></p:txBody></p:sp>"#,
        );
        let p = deck(
            &[("slide1", slide, rels(&[("rId1", "../slideLayouts/slideLayout1.xml", false)]))],
            &[0],
            vec![
                ("ppt/slideLayouts/slideLayout1.xml".into(), layout),
                ("ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(), rels(&[("rId1", "../slideMasters/slideMaster1.xml", false)])),
                ("ppt/slideMasters/slideMaster1.xml".into(), master),
                ("ppt/slideMasters/_rels/slideMaster1.xml.rels".into(), rels(&[("rId1", "../theme/theme1.xml", false)])),
                ("ppt/theme/theme1.xml".into(), theme.to_string()),
            ],
            (9144000, 6858000),
        );
        let h = render(&p, "pptx-1", "notefile://localhost/").unwrap().preview.slides.remove(0);
        // Title: position from master, 44pt, tx2 colour, centered, anchored middle.
        assert!(h.contains("left:5.000%;top:4.005%;width:90.000%;height:16.667%;"), "{h}");
        assert!(h.contains("font-size:6.111cqw"), "{h}");
        assert!(h.contains("color:#123456"), "{h}");
        assert!(h.contains("justify-content:center"), "{h}");
        // Body: position from layout, 32pt, bullet from the master body style.
        assert!(h.contains("left:10.000%;top:26.667%;width:50.000%;height:40.000%;"), "{h}");
        assert!(h.contains("font-size:4.444cqw"), "{h}");
        assert!(h.contains("pptx-bu"), "{h}");
        assert!(h.contains('•'));
        // Layout decoration is drawn behind the slide's shapes; layout/master prompts are not.
        assert!(h.contains("border-radius:50%") && h.contains("#00ff00"), "{h}");
        assert!(!h.contains("layout prompt") && !h.contains("master title"), "{h}");
        assert!(h.find("#00ff00").unwrap() < h.find("My title").unwrap());
    }

    #[test]
    fn pictures_use_the_token_route_and_only_images_are_registered() {
        let pic = r#"<p:pic><p:nvPicPr><p:cNvPr id="4" name="Pic" descr="a &lt;b&gt; chart"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rImg"/><a:srcRect l="10000" r="10000"/></p:blipFill><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="1828800" cy="914400"/></a:xfrm><a:prstGeom prst="rect"/></p:spPr></p:pic>
            <p:pic><p:nvPicPr><p:cNvPr id="5" name="Linked"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rExt"/></p:blipFill><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr></p:pic>
            <p:pic><p:nvPicPr><p:cNvPr id="6" name="Xml"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rXml"/></p:blipFill><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr></p:pic>"#;
        let p = build(
            &[
                ("ppt/presentation.xml".into(), format!(r#"<p:presentation {NS}><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#)),
                ("ppt/_rels/presentation.xml.rels".into(), rels(&[("rId1", "slides/slide1.xml", false)])),
                ("ppt/slides/slide1.xml".into(), sld(pic)),
                (
                    "ppt/slides/_rels/slide1.xml.rels".into(),
                    rels(&[("rImg", "../media/my image.png", false), ("rExt", "http://evil.example/x.png", true), ("rXml", "../presentation.xml", false)]),
                ),
            ],
            &[("ppt/media/my image.png", &[0x89, b'P', b'N', b'G'])],
        );
        let r = render(&p, "pptx-7", "notefile://localhost/").unwrap();
        let h = &r.preview.slides[0];
        assert!(h.contains(r#"src="notefile://localhost/__docx/pptx-7/ppt/media/my%20image%2Epng""#), "{h}");
        assert_eq!(r.media, HashSet::from(["ppt/media/my image.png".to_string()]));
        assert!(h.contains(r#"alt="a &lt;b&gt; chart""#));
        // 10% cropped from each side: image is 125% wide, shifted left by 12.5%.
        assert!(h.contains("left:-12.500%;top:-0.000%;width:125.000%;height:100.000%"), "{h}");
        assert!(!h.contains("evil.example") && !h.contains("presentation.xml"));
        assert_eq!(h.matches("<img").count(), 1);
        assert_eq!(crate::docx::read_media(&p, "ppt/media/my image.png").unwrap().len(), 4);
    }

    #[test]
    fn tables_render_cells_spans_and_styles() {
        let tbl = r#"<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Tbl"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="914400"/><a:ext cx="6400800" cy="1371600"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{5C22544A}</a:tableStyleId></a:tblPr><a:tblGrid><a:gridCol w="3200400"/><a:gridCol w="3200400"/></a:tblGrid>
            <a:tr h="457200"><a:tc gridSpan="2"><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Head &lt;b&gt;</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc><a:tc hMerge="1"><a:txBody><a:bodyPr/><a:lstStyle/><a:p/></a:txBody><a:tcPr/></a:tc></a:tr>
            <a:tr h="457200"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A1</a:t></a:r></a:p></a:txBody><a:tcPr anchor="ctr"><a:solidFill><a:srgbClr val="FFEEDD"/></a:solidFill></a:tcPr></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B1</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>"#;
        let h = one(tbl);
        assert!(h.contains("<table") && h.contains("colspan=\"2\""), "{h}");
        assert!(h.contains("left:10.000%;top:13.333%;width:70.000%;"), "{h}");
        assert_eq!(h.matches("<td").count(), 3, "merged cell skipped: {h}");
        assert_eq!(h.matches("<col ").count(), 2);
        assert!(h.contains("Head &lt;b&gt;") && h.contains("A1") && h.contains("B1"));
        assert!(h.contains("background:#ffeedd;") && h.contains("vertical-align:middle;"));
        // Header row falls back to the accent colour with white bold text.
        assert!(h.contains("background:#4472c4;") && h.contains("font-weight:bold;"), "{h}");
    }

    #[test]
    fn groups_map_child_coordinates_and_shapes_get_fills_and_lines() {
        let grp = r#"<p:grpSp><p:nvGrpSpPr><p:cNvPr id="9" name="G"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="1000000" y="1000000"/><a:ext cx="2000000" cy="2000000"/><a:chOff x="0" y="0"/><a:chExt cx="1000000" cy="1000000"/></a:xfrm></p:grpSpPr>
            <p:sp><p:nvSpPr><p:cNvPr id="10" name="R"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="500000" y="500000"/><a:ext cx="250000" cy="250000"/></a:xfrm><a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="4F46E5"/></a:solidFill><a:ln w="25400"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln></p:spPr></p:sp></p:grpSp>
            <p:cxnSp><p:nvCxnSpPr><p:cNvPr id="11" name="L"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr><p:spPr><a:xfrm><a:off x="0" y="3000000"/><a:ext cx="4572000" cy="0"/></a:xfrm><a:prstGeom prst="line"/><a:ln w="12700"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:ln></p:spPr></p:cxnSp>"#;
        let h = one(grp);
        // Child at 500000 → 1000000 + 500000*2 = 2000000 EMU of 9144000.
        assert!(h.contains("left:21.872%;top:29.163%;width:5.468%;height:7.291%;"), "{h}");
        assert!(h.contains("background:#4f46e5;") && h.contains("border:0.278cqw solid #000000;"), "{h}");
        assert!(h.contains("<line ") && h.contains("stroke:#ff0000;"), "{h}");
    }

    #[test]
    fn empty_or_broken_files_fail_cleanly() {
        let p = build(&[("ppt/other.xml".into(), "<x/>".into())], &[]);
        assert!(render(&p, "pptx-1", "notefile://localhost/").is_err());
        let p = deck(&[("slide1", "<not xml".into(), String::new())], &[0], vec![], (9144000, 6858000));
        let r = render(&p, "pptx-1", "notefile://localhost/").unwrap();
        assert_eq!(r.preview.slide_count, 1);
    }
}
