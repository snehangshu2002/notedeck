//! Minimal SyncTeX reader for jumping between LaTeX source and the compiled PDF.
//!
//! Records are kept flat. Coordinates are converted to PDF big points (bp)
//! measured from the page's top-left corner; `y` is the baseline.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

pub use notedeck_types::PdfLoc;

/// Scaled points per big point (1bp = 65781.76sp).
const SP_PER_BP: f64 = 65781.76;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// A box with extent: hbox `(`/`h` or vbox `[`/`v`.
    HBox,
    VBox,
    /// A point: glue, kern, math, current position.
    Leaf,
}

#[derive(Debug, Clone)]
struct Rec {
    page: u32,
    kind: Kind,
    tag: u32,
    line: u32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    d: f64,
}

pub struct Sync {
    inputs: HashMap<u32, PathBuf>,
    recs: Vec<Rec>,
}

/// Largest SyncTeX file read, unpacked. The document has a hand in what is in it.
const MAX_BYTES: u64 = 512 * 1024 * 1024;

pub fn load(path: &Path) -> Result<Sync, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut text = String::new();
    flate2::read::GzDecoder::new(file)
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| format!("Bad SyncTeX file: {e}"))?;
    Ok(parse(&text))
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<i64>().ok().map(|v| v as f64)
}

pub fn parse(text: &str) -> Sync {
    let mut inputs = HashMap::new();
    let mut recs = Vec::new();
    let mut unit = 1.0;
    let mut mag = 1.0;
    let (mut x_off, mut y_off) = (0.0, 0.0);
    let mut page = 0u32;
    let mut in_content = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Input:") {
            if let Some((tag, path)) = rest.split_once(':') {
                if let Ok(t) = tag.parse() {
                    inputs.insert(t, PathBuf::from(path));
                }
            }
            continue;
        }
        if !in_content {
            if let Some(v) = line.strip_prefix("Unit:") {
                unit = v.trim().parse().unwrap_or(1.0);
            } else if let Some(v) = line.strip_prefix("Magnification:") {
                mag = v.trim().parse::<f64>().map(|m| m / 1000.0).unwrap_or(1.0);
            } else if let Some(v) = line.strip_prefix("X Offset:") {
                x_off = num(v).unwrap_or(0.0);
            } else if let Some(v) = line.strip_prefix("Y Offset:") {
                y_off = num(v).unwrap_or(0.0);
            } else if line.starts_with("Content:") {
                in_content = true;
            }
            continue;
        }
        if line.starts_with("Postamble:") {
            break;
        }
        let Some(first) = line.chars().next() else { continue };
        match first {
            '{' => {
                page = line[1..].trim().parse().unwrap_or(page + 1);
                continue;
            }
            '}' | ']' | ')' | '!' => continue,
            _ => {}
        }
        let kind = match first {
            '(' | 'h' => Kind::HBox,
            '[' | 'v' => Kind::VBox,
            'x' | 'k' | 'g' | '$' => Kind::Leaf,
            _ => continue,
        };
        // <c>tag,line[,col]:x,y[:W,H,D | :W]
        let body = &line[1..];
        let mut parts = body.split(':');
        let (Some(tl), Some(xy)) = (parts.next(), parts.next()) else { continue };
        let mut tl = tl.split(',');
        let (Some(tag), Some(ln)) = (tl.next().and_then(|t| t.parse().ok()), tl.next().and_then(|l| l.parse().ok())) else { continue };
        let Some((xs, ys)) = xy.split_once(',') else { continue };
        let (Some(x), Some(y)) = (num(xs), num(ys)) else { continue };
        let dims: Vec<f64> = parts.next().map(|s| s.split(',').filter_map(num).collect()).unwrap_or_default();
        let s = unit * mag / SP_PER_BP;
        let (w, h, d) = match (kind, dims.as_slice()) {
            (Kind::Leaf, [w, ..]) => (*w, 0.0, 0.0),
            (_, [w, h, d, ..]) => (*w, *h, *d),
            _ => (0.0, 0.0, 0.0),
        };
        recs.push(Rec {
            page,
            kind,
            tag,
            line: ln,
            x: (x + x_off) * s,
            y: (y + y_off) * s,
            w: w * s,
            h: h * s,
            d: d * s,
        });
    }
    Sync { inputs, recs }
}

fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            o => out.push(o.as_os_str()),
        }
    }
    out
}

impl Sync {
    /// Absolute path of an input, resolving relative names against `src_dir`.
    fn input_abs(&self, tag: u32, src_dir: &Path) -> Option<PathBuf> {
        let p = self.inputs.get(&tag)?;
        Some(clean(&if p.is_absolute() { p.clone() } else { src_dir.join(p) }))
    }

    /// Tags whose file is `file` (absolute). `alias` is the build copy that stands for it.
    fn tags_for(&self, file: &Path, alias: Option<&Path>, src_dir: &Path) -> Vec<u32> {
        let file = clean(file);
        let alias = alias.map(clean);
        self.inputs
            .keys()
            .copied()
            .filter(|t| {
                let Some(abs) = self.input_abs(*t, src_dir) else { return false };
                abs == file || alias.as_ref() == Some(&abs) || same_canonical(&abs, &file)
            })
            .collect()
    }

    /// Source line → PDF location. Picks the closest line at or after `line`
    /// that produced output, and unions its boxes on the first page found.
    pub fn forward(&self, file: &Path, alias: Option<&Path>, src_dir: &Path, line: u32) -> Option<PdfLoc> {
        let tags = self.tags_for(file, alias, src_dir);
        if tags.is_empty() {
            return None;
        }
        let mine: Vec<&Rec> = self.recs.iter().filter(|r| tags.contains(&r.tag) && r.line > 0).collect();
        let target = mine
            .iter()
            .map(|r| r.line)
            .filter(|l| *l >= line)
            .min()
            .or_else(|| mine.iter().map(|r| r.line).max())?;
        let hits: Vec<&&Rec> = mine.iter().filter(|r| r.line == target).collect();
        let page = hits.iter().map(|r| r.page).min()?;
        let on_page: Vec<&&&Rec> = hits.iter().filter(|r| r.page == page).collect();
        let boxes: Vec<&&&Rec> = on_page.iter().copied().filter(|r| r.kind == Kind::HBox && r.w > 0.0).collect();
        let set: Vec<&Rec> = if boxes.is_empty() { on_page.iter().map(|r| ***r).collect() } else { boxes.iter().map(|r| ***r).collect() };
        // Union: x/width from the boxes, vertical extent from the first baseline.
        let first = set[0];
        let x0 = set.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
        let x1 = set.iter().map(|r| r.x + r.w).fold(f64::NEG_INFINITY, f64::max);
        let (top, height) = if first.h > 0.0 { (first.y - first.h, first.h + first.d) } else { (first.y - 10.0, 12.0) };
        Some(PdfLoc { page, x: x0, y: top, width: (x1 - x0).max(0.0), height })
    }

    /// PDF point (bp from top-left) → (input tag, line).
    fn inverse_tag(&self, page: u32, x: f64, y: f64) -> Option<(u32, u32)> {
        let on_page: Vec<&Rec> = self.recs.iter().filter(|r| r.page == page && r.line > 0).collect();
        let contains = |r: &Rec| x >= r.x && x <= r.x + r.w && y >= r.y - r.h && y <= r.y + r.d;
        let hbox = on_page
            .iter()
            .filter(|r| r.kind == Kind::HBox && r.w > 0.0 && contains(r))
            .min_by(|a, b| (a.w * (a.h + a.d)).total_cmp(&(b.w * (b.h + b.d))));
        if let Some(b) = hbox {
            // A leaf on the same baseline names the exact input line better than the box.
            let leaf = on_page
                .iter()
                .filter(|r| r.kind == Kind::Leaf && (r.y - b.y).abs() < 1.0 && r.x >= b.x - 1.0 && r.x <= b.x + b.w + 1.0)
                .min_by(|a, c| (a.x - x).abs().total_cmp(&(c.x - x).abs()));
            let r = leaf.copied().unwrap_or(*b);
            return Some((r.tag, r.line));
        }
        // Nothing under the point: nearest record, favouring the same line of text.
        on_page
            .iter()
            .min_by(|a, b| dist(a, x, y).total_cmp(&dist(b, x, y)))
            .map(|r| (r.tag, r.line))
    }

    /// PDF point → (absolute input path, line). `alias` maps the build copy back to `alias_target`.
    pub fn inverse(&self, page: u32, x: f64, y: f64, src_dir: &Path, alias: &Path, alias_target: &Path) -> Option<(PathBuf, u32)> {
        let (tag, line) = self.inverse_tag(page, x, y)?;
        let abs = self.input_abs(tag, src_dir)?;
        let abs = if abs == clean(alias) || same_canonical(&abs, alias) { alias_target.to_path_buf() } else { abs };
        Some((abs, line))
    }
}

fn dist(r: &Rec, x: f64, y: f64) -> f64 {
    let dx = if x < r.x { r.x - x } else if x > r.x + r.w { x - r.x - r.w } else { 0.0 };
    let dy = if y < r.y - r.h { r.y - r.h - y } else if y > r.y + r.d { y - r.y - r.d } else { 0.0 };
    dx + dy * 4.0
}

fn same_canonical(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed from a real pdflatex SyncTeX file (two lines of one paragraph + a section heading).
    const SAMPLE: &str = "SyncTeX Version:1
Input:1:/build/./main.tex
Input:2:/usr/share/texlive/article.cls
Input:3:./chapters/ch1.tex
Output:pdf
Magnification:1000
Unit:1
X Offset:0
Y Offset:0
Content:
!1234
{1
[1,10:4661699,4661699:30935039,45468122,0
(1,13:4661699,14909964:30935039,655359,0
g1,13:6254222,14909964
)
(1,16:4661699,16000000:30935039,500000,100000
g1,15:5000000,16000000
k1,16:20000000,16000000:100000
$1,16:25000000,16000000
)
(3,2:4661699,20000000:30935039,500000,100000
x3,2:4661699,20000000
)
]
}1
{2
[1,30:4661699,4661699:30935039,45468122,0
(1,30:4661699,6000000:10000000,500000,100000
)
]
}2
Postamble:
Count:12
";

    #[test]
    fn parses_records_in_bp() {
        let s = parse(SAMPLE);
        assert_eq!(s.inputs.len(), 3);
        let r = s.recs.iter().find(|r| r.line == 13 && r.kind == Kind::HBox).unwrap();
        assert!((r.x - 70.866).abs() < 0.01, "{}", r.x);
        assert!((r.y - 226.66).abs() < 0.1, "{}", r.y);
        assert_eq!(s.recs.iter().filter(|r| r.page == 2).count(), 2);
    }

    #[test]
    fn forward_finds_page_and_box() {
        let s = parse(SAMPLE);
        let src = Path::new("/lib/doc");
        let alias = Path::new("/build/main.tex");
        let loc = s.forward(Path::new("/lib/doc/main.tex"), Some(alias), src, 13).unwrap();
        assert_eq!(loc.page, 1);
        assert!((loc.x - 70.866).abs() < 0.01);
        assert!(loc.width > 400.0);
        // A line with no output maps to the next one that has some.
        assert_eq!(s.forward(Path::new("/lib/doc/main.tex"), Some(alias), src, 20).unwrap().page, 2);
        // Relative inputs resolve against the source folder.
        let ch = s.forward(Path::new("/lib/doc/chapters/ch1.tex"), Some(alias), src, 1).unwrap();
        assert!((ch.y - 19_500_000.0 / SP_PER_BP).abs() < 0.01);
        assert!((ch.height - 600_000.0 / SP_PER_BP).abs() < 0.01);
        assert!(s.forward(Path::new("/lib/doc/other.tex"), None, src, 1).is_none());
    }

    #[test]
    fn inverse_maps_point_to_line_and_unaliases_build_copy() {
        let s = parse(SAMPLE);
        let src = Path::new("/lib/doc");
        let alias = Path::new("/build/main.tex");
        let target = Path::new("/lib/doc/main.tex");
        let bp = |sp: f64| sp / SP_PER_BP;
        // On the second paragraph line near the kern at x=20000000 → line 16.
        let (p, l) = s.inverse(1, bp(19_000_000.0), bp(15_900_000.0), src, alias, target).unwrap();
        assert_eq!((p.as_path(), l), (target, 16));
        // Near the left of that line the glue from line 15 is closest.
        assert_eq!(s.inverse(1, bp(5_100_000.0), bp(15_900_000.0), src, alias, target).unwrap().1, 15);
        // In the chapter's box.
        let (p, l) = s.inverse(1, bp(6_000_000.0), bp(19_800_000.0), src, alias, target).unwrap();
        assert_eq!((p, l), (PathBuf::from("/lib/doc/chapters/ch1.tex"), 2));
        // Empty space far below anything → nearest record on the page.
        assert!(s.inverse(1, bp(6_000_000.0), bp(40_000_000.0), src, alias, target).is_some());
    }
}
