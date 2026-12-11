//! Independent verification of an edit, with hayro (never the engine's own
//! reading): structure, text, collateral pixels, overlaps, glyphs.
pub mod changes;
pub mod extract;
pub mod same;

use std::collections::{HashMap, HashSet};

use extract::{G, PageInfo};
use hayro::hayro_interpret::kurbo::{Point, Rect};
use pdfedit::rules::{self, Rule};

pub const ZOOM: f32 = 2.0;
pub(crate) const DELTA: i32 = 40;
pub(crate) const LINE_PAD: f64 = 2.0;
const UNDER_BOX: f64 = 0.4;

#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.ok)
    }
}

fn check(name: &str, details: Vec<String>) -> Check {
    Check { name: name.into(), ok: details.is_empty(), details }
}

#[derive(Debug, Clone)]
pub struct Line {
    pub glyphs: Vec<usize>,
    /// for each char of `text`, the glyph that drew it (None: an inferred space)
    pub chars: Vec<Option<usize>>,
    pub text: String,
    pub bbox: Rect,
    pub dir: (i64, i64),
}

fn rdir(d: (f64, f64)) -> (i64, i64) {
    ((d.0 * 100.0).round() as i64, (d.1 * 100.0).round() as i64)
}

/// Glyphs into lines (drawing order), with inferred spaces.
pub fn lines(gs: &[G]) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut prev: Option<&G> = None;
    for (i, g) in gs.iter().enumerate() {
        let mut new_line = true;
        let mut gap_space = false;
        if let Some(p) = prev {
            if rdir(p.dir) == rdir(g.dir) {
                let end = p.t * Point::new(p.adv, 0.0);
                let (dx, dy) = (g.origin.x - end.x, g.origin.y - end.y);
                let along = dx * p.dir.0 + dy * p.dir.1;
                let across = -dx * p.dir.1 + dy * p.dir.0;
                let em = p.size.max(g.size).max(1.0);
                if across.abs() < 0.3 * em && along > -0.6 * em && along < 3.0 * em {
                    new_line = false;
                    gap_space = along > 0.2 * em && !p.text.ends_with(char::is_whitespace) && !g.text.starts_with(char::is_whitespace);
                }
            }
        }
        if new_line {
            out.push(Line { glyphs: vec![], chars: vec![], text: String::new(), bbox: g.bbox, dir: rdir(g.dir) });
        }
        let l = out.last_mut().unwrap();
        if gap_space {
            l.text.push(' ');
            l.chars.push(None);
        }
        l.glyphs.push(i);
        l.text += &g.text;
        for _ in g.text.chars() {
            l.chars.push(Some(i));
        }
        l.bbox = l.bbox.union(g.bbox);
        prev = Some(g);
    }
    out
}

fn area(r: Rect) -> f64 {
    r.width().max(0.0) * r.height().max(0.0)
}

fn coverage(a: Rect, b: Rect) -> f64 {
    let i = a.intersect(b);
    let m = area(a).min(area(b));
    if m <= 0.0 { 0.0 } else { area(i) / m }
}

/// The line in `pool` drawn in the same place as `l`, if any.
pub(crate) fn counterpart<'a>(l: &Line, pool: &'a [Line]) -> Option<&'a Line> {
    pool.iter()
        .filter(|o| o.dir == l.dir)
        .map(|o| (coverage(l.bbox, o.bbox), o))
        .filter(|(c, _)| *c >= UNDER_BOX)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, o)| o)
}

/// Lines are grouped by drawing order and distance, so text beside an edited
/// piece can join its line. Split such a line where it leaves an edited box: the
/// part inside is checked as the edit, the rest as text nobody touched.
fn split_at_boxes(ls: Vec<Line>, gs: &[G], boxes: &[Rect]) -> Vec<Line> {
    let inside = |gi: usize| {
        let c = gs[gi].bbox.center();
        boxes.iter().position(|b| b.inflate(0.5, 0.5).contains(c))
    };
    let mut out = Vec::new();
    for l in ls {
        let keys: Vec<Option<usize>> = l.glyphs.iter().map(|&g| inside(g)).collect();
        if keys.iter().all(|k| *k == keys[0]) {
            out.push(l);
            continue;
        }
        let mut cur: Option<(Option<usize>, Line)> = None;
        for (ch, owner) in l.text.chars().zip(l.chars.iter()) {
            let key = match owner {
                Some(g) => inside(*g),
                None => cur.as_ref().map(|c| c.0).unwrap_or(None),
            };
            if cur.as_ref().is_none_or(|c| c.0 != key) {
                if let Some((_, done)) = cur.take() {
                    out.push(done);
                }
                cur = Some((key, Line { glyphs: vec![], chars: vec![], text: String::new(), bbox: Rect::ZERO, dir: l.dir }));
            }
            let piece = &mut cur.as_mut().unwrap().1;
            piece.text.push(ch);
            piece.chars.push(*owner);
            if let Some(g) = owner {
                if piece.glyphs.last() != Some(g) {
                    piece.bbox = if piece.glyphs.is_empty() { gs[*g].bbox } else { piece.bbox.union(gs[*g].bbox) };
                    piece.glyphs.push(*g);
                }
            }
        }
        if let Some((_, done)) = cur.take() {
            out.push(done);
        }
    }
    // a piece made only of inferred spaces carries nothing to check
    out.retain(|l| !l.glyphs.is_empty());
    out
}

/// Every letter of `l` is still drawn on the other side: same character, same
/// place, same size. Lines are grouped by drawing order and distance, so taking
/// text away beside a line can regroup it without changing a single letter.
fn same_letters_in_place(l: &Line, own: &[G], other: &[G]) -> bool {
    l.glyphs.iter().map(|&i| &own[i]).filter(|g| !g.text.trim().is_empty()).all(|g| {
        other.iter().any(|h| {
            h.text == g.text
                && (h.origin.x - g.origin.x).abs() < 0.25
                && (h.origin.y - g.origin.y).abs() < 0.25
                && (h.size - g.size).abs() < 0.05
        })
    })
}

fn strip_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn reading(ls: &[Line]) -> String {
    let mut v: Vec<&Line> = ls.iter().collect();
    v.sort_by(|a, b| {
        a.bbox.y0.round().total_cmp(&b.bbox.y0.round()).then(a.bbox.x0.total_cmp(&b.bbox.x0))
    });
    v.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

fn stream(ls: &[Line]) -> String {
    ls.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

// ── checks ─────────────────────────────────────────────────────────────

fn structure(a: &[PageInfo], b: &[PageInfo]) -> Check {
    let mut d = Vec::new();
    if a.len() != b.len() {
        d.push(format!("page count {} -> {}", a.len(), b.len()));
    }
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let n = i + 1;
        if (x.width - y.width).abs() > 0.01 || (x.height - y.height).abs() > 0.01 {
            d.push(format!("page {n}: size {:.1}x{:.1} -> {:.1}x{:.1}", x.width, x.height, y.width, y.height));
        }
        if x.rotation != y.rotation {
            d.push(format!("page {n}: rotation {} -> {}", x.rotation, y.rotation));
        }
        if x.annots != y.annots {
            d.push(format!("page {n}: annotations {} -> {}", x.annots, y.annots));
        }
        if x.images != y.images {
            d.push(format!("page {n}: images {} -> {}", x.images, y.images));
        }
        if x.links != y.links {
            d.push(format!("page {n}: links {} -> {}", x.links, y.links));
        }
    }
    check("structure", d)
}

fn text(a: &[PageInfo], b: &[PageInfo], rules: &[Rule]) -> Check {
    let mut d = Vec::new();
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let (lx, ly) = (lines(&x.glyphs), lines(&y.glyphs));
        // a search that gives up proves nothing: the page can't be called right
        let wanted = match (rules::apply_text(&stream(&lx), rules), rules::apply_text(&reading(&lx), rules)) {
            (Ok(s), Ok(r)) => (s, r),
            (Err(e), _) | (_, Err(e)) => {
                d.push(format!("page {}: {e}", i + 1));
                continue;
            }
        };
        let ok = strip_ws(&wanted.0) == strip_ws(&stream(&ly)) || strip_ws(&wanted.1) == strip_ws(&reading(&ly));
        if !ok {
            let want: Vec<String> = wanted.1.lines().map(String::from).collect();
            let got: Vec<String> = reading(&ly).lines().map(String::from).collect();
            let wset: HashSet<&String> = want.iter().collect();
            let gset: HashSet<&String> = got.iter().collect();
            let mut diff: Vec<String> = want.iter().filter(|l| !gset.contains(l)).map(|l| format!("- {l}")).collect();
            diff.extend(got.iter().filter(|l| !wset.contains(l)).map(|l| format!("+ {l}")));
            diff.truncate(12);
            d.push(format!("page {}: text differs from expected:\n      {}", i + 1, diff.join("\n      ")));
        }
    }
    check("text", d)
}

/// Lines whose text changed (both versions' boxes), per page.
fn changed(a: &PageInfo, b: &PageInfo) -> (Vec<Rect>, HashSet<usize>) {
    let (la, lb) = (lines(&a.glyphs), lines(&b.glyphs));
    let mut regions = Vec::new();
    let mut out_glyphs = HashSet::new();
    let add = |l: &Line, gs: &[G], regions: &mut Vec<Rect>| {
        if l.dir == (100, 0) {
            regions.push(l.bbox);
        } else {
            regions.extend(l.glyphs.iter().map(|&g| gs[g].bbox.inflate(0.1 * gs[g].size, 0.1 * gs[g].size)));
        }
    };
    for l in &lb {
        if counterpart(l, &la).map(|o| &o.text) != Some(&l.text) {
            add(l, &b.glyphs, &mut regions);
            out_glyphs.extend(l.glyphs.iter().copied());
        }
    }
    for l in &la {
        if counterpart(l, &lb).map(|o| &o.text) != Some(&l.text) {
            add(l, &a.glyphs, &mut regions);
        }
    }
    (regions, out_glyphs)
}

pub(crate) fn gray(bm: &render_bm::Bitmap) -> Vec<i32> {
    bm.rgba.chunks(4).map(|p| (p[0] as i32 * 299 + p[1] as i32 * 587 + p[2] as i32 * 114) / 1000).collect()
}

pub(crate) mod render_bm {
    pub struct Bitmap {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }
}

pub(crate) fn draw(pdf: &hayro::hayro_syntax::Pdf, i: usize) -> Option<render_bm::Bitmap> {
    use hayro::vello_cpu::color::palette::css::WHITE;
    let page = pdf.pages().get(i)?;
    let cache = hayro::RenderCache::new();
    let pix = hayro::render(
        page,
        &cache,
        &hayro::hayro_interpret::InterpreterSettings::default(),
        // unhinted, like MuPDF: hinting snaps outlines to the pixel grid differently per font program
        &hayro::RenderSettings { hinting: false, ..Default::default() },
        &hayro::PixmapSettings { x_scale: ZOOM, y_scale: ZOOM, bg_color: WHITE },
    );
    Some(render_bm::Bitmap { width: pix.width() as u32, height: pix.height() as u32, rgba: pix.data_as_u8_slice().to_vec() })
}

fn collateral(pa: &hayro::hayro_syntax::Pdf, pb: &hayro::hayro_syntax::Pdf, a: &[PageInfo], b: &[PageInfo], extra: &HashMap<usize, Vec<Rect>>, same: &[bool]) -> Check {
    let mut d = Vec::new();
    for i in 0..a.len().min(b.len()) {
        // a page made of exactly the same objects draws the same: no need to draw it twice
        if same.get(i) == Some(&true) {
            continue;
        }
        let (Some(x), Some(y)) = (draw(pa, i), draw(pb, i)) else { continue };
        if (x.width, x.height) != (y.width, y.height) {
            d.push(format!("page {}: drawn size differs", i + 1));
            continue;
        }
        let (gx, gy) = (gray(&x), gray(&y));
        let mut allowed = vec![false; gx.len()];
        let (regions, _) = changed(&a[i], &b[i]);
        for r in regions.iter().chain(extra.get(&i).into_iter().flatten()) {
            let r = r.inflate(LINE_PAD, LINE_PAD);
            let z = ZOOM as f64;
            let (x0, y0) = ((r.x0 * z).max(0.0) as usize, (r.y0 * z).max(0.0) as usize);
            let (x1, y1) = (((r.x1 * z) as usize + 1).min(x.width as usize), ((r.y1 * z) as usize + 1).min(x.height as usize));
            for yy in y0..y1 {
                for xx in x0..x1 {
                    allowed[yy * x.width as usize + xx] = true;
                }
            }
        }
        let (mut n, mut bb) = (0usize, [usize::MAX, usize::MAX, 0, 0]);
        for k in 0..gx.len() {
            if (gx[k] - gy[k]).abs() > DELTA && !allowed[k] {
                n += 1;
                let (px, py) = (k % x.width as usize, k / x.width as usize);
                bb = [bb[0].min(px), bb[1].min(py), bb[2].max(px), bb[3].max(py)];
            }
        }
        if n > 0 {
            let z = ZOOM as f64;
            d.push(format!(
                "page {}: {n} px changed outside edited lines, around ({:.0},{:.0})-({:.0},{:.0}) pt",
                i + 1,
                bb[0] as f64 / z,
                bb[1] as f64 / z,
                bb[2] as f64 / z,
                bb[3] as f64 / z
            ));
        }
    }
    check("collateral", d)
}

/// The middle of a glyph's box (a quad on the page): two glyphs whose middles
/// meet overlap for real.
fn core(g: &G) -> [Point; 4] {
    let a = g.adv.max(1.0);
    [Point::new(0.15 * a, 50.0), Point::new(0.85 * a, 50.0), Point::new(0.85 * a, 550.0), Point::new(0.15 * a, 550.0)].map(|p| g.t * p)
}

/// Do two convex quads intersect (separating axis test)?
fn quads_meet(a: &[Point; 4], b: &[Point; 4]) -> bool {
    for poly in [a, b] {
        for i in 0..4 {
            let (p, q) = (poly[i], poly[(i + 1) % 4]);
            let n = (q.y - p.y, p.x - q.x);
            let proj = |s: &[Point; 4]| {
                s.iter().map(|r| r.x * n.0 + r.y * n.1).fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
            };
            let ((a0, a1), (b0, b1)) = (proj(a), proj(b));
            if a1 <= b0 + 1e-9 || b1 <= a0 + 1e-9 {
                return false;
            }
        }
    }
    true
}

/// Upright box around a quad: quads whose boxes don't touch can't meet.
fn quad_box(q: &[Point; 4]) -> [f64; 4] {
    q.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)])
}

fn overlap_pairs(gs: &[G], only: Option<&HashSet<usize>>) -> HashSet<(String, String, i64, i64, i64, i64)> {
    let mut out = HashSet::new();
    let cores: Vec<[Point; 4]> = gs.iter().map(core).collect();
    let boxes: Vec<[f64; 4]> = cores.iter().map(quad_box).collect();
    let inked: Vec<bool> = gs.iter().map(|g| g.draws && !g.text.trim().is_empty()).collect();
    // sweep along x: only glyphs whose boxes share some x are compared
    let mut order: Vec<usize> = (0..gs.len()).filter(|&i| inked[i]).collect();
    order.sort_by(|&i, &j| boxes[i][0].total_cmp(&boxes[j][0]));
    for (n, &i) in order.iter().enumerate() {
        for &j in &order[n + 1..] {
            if boxes[j][0] >= boxes[i][2] {
                break;
            }
            if boxes[j][1] >= boxes[i][3] || boxes[i][1] >= boxes[j][3] {
                continue;
            }
            if let Some(o) = only {
                if !o.contains(&i) && !o.contains(&j) {
                    continue;
                }
            }
            let (i, j) = (i.min(j), i.max(j));
            if quads_meet(&cores[i], &cores[j]) {
                out.insert((
                    gs[i].text.clone(),
                    gs[j].text.clone(),
                    gs[i].origin.x.round() as i64,
                    gs[i].origin.y.round() as i64,
                    gs[j].origin.x.round() as i64,
                    gs[j].origin.y.round() as i64,
                ));
            }
        }
    }
    out
}

fn overlap(a: &[PageInfo], b: &[PageInfo]) -> Check {
    overlap_except(a, b, &HashMap::new())
}

fn overlap_except(a: &[PageInfo], b: &[PageInfo], moved: &HashMap<usize, Vec<Rect>>) -> Check {
    let mut d = Vec::new();
    for i in 0..a.len().min(b.len()) {
        let (_, touched) = changed(&a[i], &b[i]);
        if touched.is_empty() {
            continue;
        }
        let after = overlap_pairs(&b[i].glyphs, Some(&touched));
        if after.is_empty() {
            continue;
        }
        let before: HashSet<(String, String, i64, i64)> =
            overlap_pairs(&a[i].glyphs, None).into_iter().map(|(x, y, ax, ay, _, _)| (x, y, ax, ay)).collect();
        let inside = |x: i64, y: i64| moved.get(&i).is_some_and(|rs| rs.iter().any(|r| r.inflate(1.0, 1.0).contains(Point::new(x as f64, y as f64))));
        for (x, y, ax, ay, bx, by) in after {
            if inside(ax, ay) && inside(bx, by) {
                continue;
            }
            let was = (-1..=1).any(|dx| (-1..=1).any(|dy| before.contains(&(x.clone(), y.clone(), ax + dx, ay + dy))));
            if !was {
                d.push(format!("page {}: {x:?} and {y:?} now overlap near ({ax},{ay}) pt", i + 1));
            }
        }
    }
    d.sort();
    d.dedup();
    d.truncate(20);
    check("overlap", d)
}

fn same_outline(a: &[(f64, f64)], b: &[(f64, f64)]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(p, q)| (p.0.is_nan() && q.0.is_nan()) || ((p.0 - q.0).abs() < 0.5 && (p.1 - q.1).abs() < 0.5))
}

fn glyphs(a: &[PageInfo], b: &[PageInfo], new_strings: &[String]) -> Check {
    let mut d = Vec::new();
    let wanted: HashSet<String> = new_strings.iter().flat_map(|s| s.chars()).filter(|c| !c.is_whitespace()).map(String::from).collect();
    // every outline the original draws for (font, letter)
    let mut known: HashMap<(String, String), Vec<Vec<(f64, f64)>>> = HashMap::new();
    for p in a {
        for g in &p.glyphs {
            if let (false, Some(o)) = (g.font.is_empty(), &g.outline) {
                let e = known.entry((g.font.clone(), g.text.clone())).or_default();
                if !e.iter().any(|x| same_outline(x, o)) {
                    e.push(o.clone());
                }
            }
        }
    }
    for i in 0..a.len().min(b.len()) {
        let (_, touched) = changed(&a[i], &b[i]);
        for &gi in &touched {
            let g = &b[i].glyphs[gi];
            if !wanted.contains(&g.text) {
                continue;
            }
            if !g.draws {
                d.push(format!("page {}: the new {:?} is invisible (its glyph is empty)", i + 1, g.text));
                continue;
            }
            if let (false, Some(o)) = (g.font.is_empty(), &g.outline) {
                if let Some(orig) = known.get(&(g.font.clone(), g.text.clone())) {
                    if !orig.iter().any(|x| same_outline(x, o)) {
                        d.push(format!("page {}: the new {:?} is drawn differently from the original's {:?} in {}", i + 1, g.text, g.text, g.font));
                    }
                }
            }
        }
    }
    d.sort();
    d.dedup();
    check("glyphs", d)
}

/// Verify a find-and-replace: `out` must be `org` with `rules` applied and nothing else.
pub fn verify_replace(org: &[u8], out: &[u8], password: Option<&str>, rules: &[Rule], new_strings: &[String]) -> Report {
    let (pa, pb) = match (extract::open(org, password), extract::open(out, password)) {
        (Ok(a), Ok(b)) => (a, b),
        (_, Err(e)) => return Report { checks: vec![check("structure", vec![format!("the result can't be opened: {e}")])] },
        (Err(e), _) => return Report { checks: vec![check("structure", vec![format!("the original can't be opened: {e}")])] },
    };
    let (a, b) = (extract::pages(&pa), extract::pages(&pb));
    let mut st = structure(&a, &b);
    st.details.extend(syntax(org, out, password));
    st.details.extend(same::leftovers(out, password));
    st.ok = st.details.is_empty();
    Report {
        checks: vec![
            st,
            text(&a, &b, rules),
            collateral(&pa, &pb, &a, &b, &HashMap::new(), &same::pages(org, out, password)),
            overlap(&a, &b),
            glyphs(&a, &b, new_strings),
        ],
    }
}

// ── editor saves ───────────────────────────────────────────────────────

/// An edited line on one page it is drawn on (view space).
#[derive(Debug, Clone)]
pub struct Expected {
    pub page: usize,
    pub rect: [f64; 4],
    pub old: String,
    pub new: String,
}

/// Text added on a page, where it was placed (view space).
#[derive(Debug, Clone)]
pub struct Added {
    pub page: usize,
    pub rect: [f64; 4],
    pub text: String,
    /// a moved line: its own letters may overlap as they always did (slanted text)
    pub moved: bool,
    /// a re-wrapped paragraph: where it was (it may only grow into empty space)
    pub old_rect: Option<[f64; 4]>,
}

pub const ROOM: &str = "there isn't enough empty space below this paragraph for the longer text; shorten it, or move what's below first";

/// A paragraph that grew may only use space that was empty in the original.
fn paragraph_room(pa: &hayro::hayro_syntax::Pdf, b: &[PageInfo], added: &[Added]) -> Vec<String> {
    let mut d = Vec::new();
    for x in added {
        let Some(old) = x.old_rect else { continue };
        let Some(p) = b.get(x.page) else { continue };
        let region = r4(&x.rect);
        let bottom = lines(&p.glyphs)
            .iter()
            .filter(|l| l.bbox.intersect(region).area() > 0.0 && !strip_ws(&l.text).is_empty())
            .map(|l| l.bbox.y1)
            .fold(f64::MIN, f64::max);
        if bottom <= old[3] + 0.5 {
            continue;
        }
        let Some(bm) = draw(pa, x.page) else { continue };
        let g = gray(&bm);
        let z = ZOOM as f64;
        let (w, h) = (bm.width as usize, bm.height as usize);
        let (x0, x1) = ((old[0] * z).max(0.0) as usize, ((old[2] * z) as usize).min(w));
        let (y0, y1) = (((old[3] + 0.5) * z).max(0.0) as usize, ((bottom * z) as usize).min(h));
        let ink = (y0..y1).any(|yy| (x0..x1).any(|xx| g[yy * w + xx] < 255 - DELTA));
        if ink {
            d.push(format!("page {}: {ROOM}", x.page + 1));
        }
    }
    d
}

/// A re-wrapped paragraph uses only the styles (font, size) it had.
fn paragraph_styles(a: &[PageInfo], b: &[PageInfo], added: &[Added]) -> Vec<String> {
    let mut d = Vec::new();
    for x in added {
        let Some(old) = x.old_rect else { continue };
        let style = |p: &PageInfo, r: Rect| -> HashSet<(String, i64)> {
            p.glyphs.iter().filter(|g| !g.text.trim().is_empty() && g.bbox.intersect(r).area() > 0.5 * g.bbox.area()).map(|g| (g.font.clone(), (g.size * 10.0).round() as i64)).collect()
        };
        let (Some(pa), Some(pb)) = (a.get(x.page), b.get(x.page)) else { continue };
        let had = style(pa, r4(&old).inflate(1.0, 1.0));
        let has = style(pb, r4(&x.rect));
        if let Some((f, sz)) = has.difference(&had).next() {
            if !had.is_empty() {
                d.push(format!("page {}: the re-wrapped paragraph has text in a style it didn't have ({f} {} pt)", x.page + 1, *sz as f64 / 10.0));
            }
        }
    }
    d
}

/// Added and moved text must be visible where it lands (not cut away by a clip).
fn visible(b: &[PageInfo], added: &[Added]) -> Vec<String> {
    let mut d = Vec::new();
    for x in added {
        let Some(p) = b.get(x.page) else { continue };
        let r = r4(&x.rect);
        let m = r.width().max(r.height()) * 0.15 + 2.0;
        let rr = r.inflate(m, m);
        let inside: Vec<&G> = p.glyphs.iter().filter(|g| rr.contains(g.t * Point::new(g.adv / 2.0, 300.0))).collect();
        let seen: String = inside.iter().filter(|g| g.visible).map(|g| g.text.as_str()).collect();
        let all: String = inside.iter().map(|g| g.text.as_str()).collect();
        if strip_ws(&all).contains(&strip_ws(&x.text)) && !strip_ws(&seen).contains(&strip_ws(&x.text)) {
            d.push(format!(
                "page {}: the {} text {:?} would be hidden there (cut off by a clipping area)",
                x.page + 1,
                if x.moved { "moved" } else { "added" },
                x.text
            ));
        }
    }
    d
}

const TIE: f64 = 0.01;
const ADDED_MARGIN: f64 = 0.3;
const GRAPHICS_MARGIN: f64 = 1.0;

fn r4(v: &[f64; 4]) -> Rect {
    Rect::new(v[0], v[1], v[2], v[3])
}

/// Index of the box `r` shares most with (at least UNDER_BOX), and that share.
fn best(r: Rect, boxes: &[Rect]) -> (Option<usize>, f64) {
    let mut out = (None, 0.0);
    for (k, b) in boxes.iter().enumerate() {
        let c = coverage(r, *b);
        if c >= UNDER_BOX && c > out.1 {
            out = (Some(k), c);
        }
    }
    out
}

enum Want {
    Text(String),
    Ambiguous,
}

/// The joined original lines with `old` → `new` applied once on the entry's own line.
fn expected_line(was: &[(String, f64)], old: &str, new: &str) -> Want {
    let texts: Vec<String> = was.iter().map(|(t, _)| strip_ws(t)).collect();
    let before: String = texts.concat();
    if old.is_empty() || texts.is_empty() {
        return Want::Text(new.to_string());
    }
    let k = (0..was.len()).max_by(|&a, &b| was[a].1.total_cmp(&was[b].1)).unwrap();
    let lo: usize = texts[..k].iter().map(|t| t.chars().count()).sum();
    let hi = lo + texts[k].chars().count();
    let bc: Vec<char> = before.chars().collect();
    let oc: Vec<char> = old.chars().collect();
    let hits: Vec<usize> = (0..=bc.len().saturating_sub(oc.len()))
        .filter(|&at| bc.len() >= oc.len() && bc[at..at + oc.len()] == oc[..] && at < hi && at + oc.len() > lo)
        .collect();
    match hits.len() {
        0 => Want::Text(new.to_string()),
        1 => {
            let at = hits[0];
            Want::Text(bc[..at].iter().collect::<String>() + new + &bc[at + oc.len()..].iter().collect::<String>())
        }
        _ => Want::Ambiguous,
    }
}

fn edited_text(a: &[PageInfo], b: &[PageInfo], expected: &[Expected], added: &[Added]) -> Check {
    let mut d = Vec::new();
    for i in 0..a.len().min(b.len()) {
        let entries: Vec<(Rect, String, String)> = expected
            .iter()
            .filter(|e| e.page == i)
            .map(|e| (r4(&e.rect), strip_ws(&e.old), strip_ws(&e.new)))
            .filter(|e| e.1 != e.2)
            .collect();
        let adds: Vec<(Rect, String)> = added.iter().filter(|x| x.page == i).map(|x| (r4(&x.rect), x.text.clone())).collect();
        let boxes: Vec<Rect> = entries.iter().map(|e| e.0).collect();
        let add_boxes: Vec<Rect> = adds.iter().map(|x| x.0).collect();
        // only the original is split: new text may run past the old box
        let (lo, lt) = (split_at_boxes(lines(&a[i].glyphs), &a[i].glyphs, &boxes), lines(&b[i].glyphs));
        let mut owned: Vec<(Vec<(String, f64)>, Vec<String>)> = vec![(vec![], vec![]); entries.len()];
        let mut drawn: Vec<Vec<String>> = vec![vec![]; adds.len()];
        for side in 0..2 {
            let (own, other) = if side == 0 { (&lo, &lt) } else { (&lt, &lo) };
            for l in own.iter() {
                let (k, cov) = best(l.bbox, &boxes);
                let m = counterpart(l, other);
                if side == 1 && !adds.is_empty() {
                    let unchanged = m.is_some_and(|m| strip_ws(&m.text) == strip_ws(&l.text) && best(m.bbox, &boxes).0.is_none());
                    let (ai, cov_a) = if unchanged { (None, 0.0) } else { best(l.bbox, &add_boxes) };
                    if let Some(ai) = ai {
                        if k.is_none() || cov_a >= cov - TIE || (entries[k.unwrap()].2.is_empty() && strip_ws(&l.text) == strip_ws(&adds[ai].1)) {
                            drawn[ai].push(l.text.clone());
                            continue;
                        }
                    }
                }
                if let Some(k) = k {
                    if side == 0 {
                        owned[k].0.push((l.text.clone(), cov));
                    } else {
                        owned[k].1.push(l.text.clone());
                    }
                    continue;
                }
                if !strip_ws(&l.text).is_empty()
                    && m.is_none_or(|m| strip_ws(&m.text) != strip_ws(&l.text))
                    && !same_letters_in_place(l, if side == 0 { &a[i].glyphs } else { &b[i].glyphs }, if side == 0 { &b[i].glyphs } else { &a[i].glyphs })
                {
                    let what = if side == 0 { format!("{:?} -> (gone)", l.text) } else { format!("(new) {:?}", l.text) };
                    d.push(format!("page {}: text changed where nothing was edited: {what}", i + 1));
                }
            }
        }
        for ((_, text), now) in adds.iter().zip(&drawn) {
            let got = strip_ws(&now.concat());
            if got.is_empty() {
                d.push(format!("page {}: the added text {text:?} is not where it was placed", i + 1));
            } else if got != strip_ws(text) {
                d.push(format!("page {}: the added text reads {:?}, expected {text:?}", i + 1, now.join(" ")));
            }
        }
        for ((_, old, new), (was, now)) in entries.iter().zip(&owned) {
            match expected_line(was, old, new) {
                Want::Ambiguous => d.push(format!(
                    "page {}: this line can't be checked safely because identical text sits right next to it; edit a longer piece of the line",
                    i + 1
                )),
                Want::Text(want) => {
                    if strip_ws(&now.concat()) != want {
                        d.push(format!("page {}: the edited line reads {:?}, expected {want:?}", i + 1, now.join(" ")));
                    }
                }
            }
        }
    }
    check("text", d)
}

fn structure_with(a: &[PageInfo], b: &[PageInfo], image_delta: &HashMap<usize, i64>) -> Check {
    let mut c = structure(a, b);
    c.details.retain(|x| !x.contains(": images "));
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let want = image_delta.get(&i).copied().unwrap_or(0);
        if y.images as i64 - x.images as i64 != want {
            c.details.push(format!("page {}: images {} -> {}", i + 1, x.images, y.images));
        }
    }
    c.ok = c.details.is_empty();
    c
}

/// Verify an editor save: only the edited lines changed (each to its new text),
/// the added text is where it was placed, and nothing else changed except
/// inside `graphics` boxes (drawn items, moved or deleted images).
pub fn verify_edits(
    org: &[u8],
    out: &[u8],
    password: Option<&str>,
    expected: &[Expected],
    added: &[Added],
    graphics: &[(usize, [f64; 4])],
    image_delta: &HashMap<usize, i64>,
) -> Report {
    let (pa, pb) = match (extract::open(org, password), extract::open(out, password)) {
        (Ok(a), Ok(b)) => (a, b),
        (_, Err(e)) => return Report { checks: vec![check("structure", vec![format!("the result can't be opened: {e}")])] },
        (Err(e), _) => return Report { checks: vec![check("structure", vec![format!("the original can't be opened: {e}")])] },
    };
    let (a, b) = (extract::pages(&pa), extract::pages(&pb));
    let mut extra: HashMap<usize, Vec<Rect>> = HashMap::new();
    for x in added {
        let r = r4(&x.rect);
        let m = ADDED_MARGIN * r.height().min(r.width()).max(1.0);
        extra.entry(x.page).or_default().push(r.inflate(m, m));
    }
    // lines a deletion removes may change wholly
    for e in expected.iter().filter(|e| strip_ws(&e.new).is_empty() && !strip_ws(&e.old).is_empty()) {
        if let Some(p) = a.get(e.page) {
            for l in lines(&p.glyphs) {
                if coverage(l.bbox, r4(&e.rect)) >= UNDER_BOX {
                    extra.entry(e.page).or_default().push(l.bbox);
                }
            }
        }
    }
    for (p, r) in graphics {
        extra.entry(*p).or_default().push(r4(r).inflate(GRAPHICS_MARGIN, GRAPHICS_MARGIN));
    }
    let mut moved: HashMap<usize, Vec<Rect>> = HashMap::new();
    for x in added.iter().filter(|x| x.moved) {
        moved.entry(x.page).or_default().push(r4(&x.rect));
    }
    let mut new_strings: Vec<String> = expected.iter().map(|e| e.new.clone()).collect();
    new_strings.extend(added.iter().map(|x| x.text.clone()));
    let mut text = edited_text(&a, &b, expected, added);
    let more: Vec<String> = visible(&b, added).into_iter().chain(paragraph_room(&pa, &b, added)).chain(paragraph_styles(&a, &b, added)).collect();
    if !more.is_empty() {
        text.details.extend(more);
        text.ok = false;
    }
    let mut st = structure_with(&a, &b, image_delta);
    st.details.extend(syntax(org, out, password));
    st.details.extend(same::leftovers(out, password));
    st.ok = st.details.is_empty();
    Report {
        checks: vec![
            st,
            text,
            collateral(&pa, &pb, &a, &b, &extra, &same::pages(org, out, password)),
            overlap_except(&a, &b, &moved),
            glyphs(&a, &b, &new_strings),
        ],
    }
}

// ── page tools and password tools ──────────────────────────────────────

fn page_text(p: &PageInfo) -> String {
    p.glyphs.iter().map(|g| g.text.as_str()).collect::<String>().chars().filter(|c| !c.is_whitespace()).collect()
}

/// Gray pixels of a bitmap turned clockwise by `quarter` quarter turns.
fn turned(bm: &render_bm::Bitmap, quarter: i64) -> (usize, usize, Vec<i32>) {
    let (w, h) = (bm.width as usize, bm.height as usize);
    let g = gray(bm);
    match quarter.rem_euclid(4) {
        0 => (w, h, g),
        1 => {
            let mut o = vec![255; w * h];
            for y in 0..h {
                for x in 0..w {
                    o[x * h + (h - 1 - y)] = g[y * w + x];
                }
            }
            (h, w, o)
        }
        2 => (w, h, g.into_iter().rev().collect()),
        _ => {
            let mut o = vec![255; w * h];
            for y in 0..h {
                for x in 0..w {
                    o[(w - 1 - x) * h + y] = g[y * w + x];
                }
            }
            (h, w, o)
        }
    }
}

/// One output page against what it should show: a source page turned by `rotate`, or a blank page.
pub enum Planned<'a> {
    Page { bytes: &'a [u8], password: Option<&'a str>, page: usize, rotate: i64 },
    Blank,
}

/// The output has exactly the planned pages, each reading and drawing like its source.
pub fn verify_pages(out: &[u8], password: Option<&str>, plan: &[Planned]) -> Report {
    let pb = match extract::open(out, password) {
        Ok(p) => p,
        Err(e) => return Report { checks: vec![check("structure", vec![format!("the result can't be opened: {e}")])] },
    };
    let b = extract::pages(&pb);
    let (mut ds, mut dt, mut dp) = (Vec::new(), Vec::new(), Vec::new());
    if b.len() != plan.len() {
        ds.push(format!("page count {} instead of {}", b.len(), plan.len()));
    }
    let mut opened: HashMap<*const u8, (hayro::hayro_syntax::Pdf, Vec<PageInfo>)> = HashMap::new();
    for (i, e) in plan.iter().enumerate().take(b.len()) {
        let n = i + 1;
        match e {
            Planned::Blank => {
                if !b[i].glyphs.is_empty() || b[i].images > 0 {
                    ds.push(format!("page {n}: should be blank"));
                }
            }
            Planned::Page { bytes, password, page, rotate } => {
                let key = bytes.as_ptr();
                if let std::collections::hash_map::Entry::Vacant(v) = opened.entry(key) {
                    match extract::open(bytes, *password) {
                        Ok(p) => {
                            let info = extract::pages(&p);
                            v.insert((p, info));
                        }
                        Err(e) => {
                            ds.push(format!("page {n}: its source can't be opened ({e})"));
                            continue;
                        }
                    }
                }
                let (src_pdf, src) = &opened[&key];
                let Some(s) = src.get(*page) else {
                    ds.push(format!("page {n}: its source page is gone"));
                    continue;
                };
                let (sw, sh) = if rotate % 180 == 0 { (s.width, s.height) } else { (s.height, s.width) };
                if (sw - b[i].width).abs() > 0.5 || (sh - b[i].height).abs() > 0.5 {
                    ds.push(format!("page {n}: size {:.0}x{:.0} instead of {sw:.0}x{sh:.0}", b[i].width, b[i].height));
                }
                if (s.rotation as i64 + rotate).rem_euclid(360) != b[i].rotation as i64 {
                    ds.push(format!("page {n}: turned {} instead of {}", b[i].rotation, (s.rotation as i64 + rotate).rem_euclid(360)));
                }
                if s.annots != b[i].annots || s.links != b[i].links || s.images != b[i].images {
                    ds.push(format!("page {n}: annotations, links or images differ from the source page"));
                }
                if page_text(s) != page_text(&b[i]) {
                    dt.push(format!("page {n}: its text differs from the source page"));
                }
                if *rotate != 0 {
                    // turned: every letter where the turn puts it (pixels would differ by rounding)
                    let q = (rotate / 90).rem_euclid(4);
                    let turn = |x: f64, y: f64| match q {
                        1 => (s.height - y, x),
                        2 => (s.width - x, s.height - y),
                        _ => (y, s.width - x),
                    };
                    let off = s.glyphs.iter().zip(&b[i].glyphs).filter(|(g, h)| {
                        let (ex, ey) = turn(g.origin.x, g.origin.y);
                        (ex - h.origin.x).abs() > 0.5 || (ey - h.origin.y).abs() > 0.5
                    });
                    let n_off = off.count();
                    if n_off > 0 || s.glyphs.len() != b[i].glyphs.len() {
                        dp.push(format!("page {n}: {n_off} letters aren't where the turn puts them"));
                    }
                    continue;
                }
                if let (Some(x), Some(y)) = (draw(src_pdf, *page), draw(&pb, i)) {
                    let (w, h, g) = turned(&x, rotate / 90);
                    let gy = gray(&y);
                    if (w, h) != (y.width as usize, y.height as usize) {
                        dp.push(format!("page {n}: drawn size differs from the source page"));
                    } else {
                        let bad = g.iter().zip(&gy).filter(|(p, q)| (*p - *q).abs() > DELTA).count();
                        if bad > 0 {
                            dp.push(format!("page {n}: {bad} px differ from the source page"));
                        }
                    }
                }
            }
        }
    }
    ds.extend(same::leftovers(out, password));
    Report { checks: vec![check("structure", ds), check("text", dt), check("collateral", dp)] }
}

/// `b` is the same document as `a`, page for page (password tools).
pub fn verify_same_document(a: &[u8], pa: Option<&str>, b: &[u8], pb: Option<&str>) -> Report {
    let n = match extract::open(a, pa) {
        Ok(p) => extract::pages(&p).len(),
        Err(e) => return Report { checks: vec![check("structure", vec![format!("the original can't be opened: {e}")])] },
    };
    let plan: Vec<Planned> = (0..n).map(|page| Planned::Page { bytes: a, password: pa, page, rotate: 0 }).collect();
    verify_pages(b, pb, &plan)
}

// ── instructions a strict reader understands ─────────────────────────────

const OPERATORS: &[&str] = &[
    "b", "B", "b*", "B*", "BDC", "BI", "BMC", "BT", "BX", "c", "cm", "CS", "cs", "d", "d0", "d1", "Do", "DP", "EI", "EMC", "ET", "EX", "f", "F", "f*",
    "G", "g", "gs", "h", "i", "ID", "j", "J", "K", "k", "l", "m", "M", "MP", "n", "q", "Q", "re", "RG", "rg", "ri", "s", "S", "SC", "sc", "SCN", "scn",
    "sh", "T*", "Tc", "Td", "TD", "Tf", "Tj", "TJ", "TL", "Tm", "Tr", "Ts", "Tw", "Tz", "v", "w", "W", "W*", "y", "'", "\"",
];

fn operators(bytes: &[u8], password: Option<&str>) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(doc) = pdfedit::pdf::open(bytes, password) else { return out };
    for t in pdfedit::targets::targets(&doc) {
        if let Ok(ops) = t.operations(&doc) {
            out.extend(ops.into_iter().map(|o| o.operator));
        }
    }
    out
}

/// Every drawing instruction of the result is one a strict reader knows (or was there before).
fn syntax(org: &[u8], out: &[u8], password: Option<&str>) -> Vec<String> {
    let before = operators(org, password);
    let mut bad: Vec<String> = operators(out, password).into_iter().filter(|o| !OPERATORS.contains(&o.as_str()) && !before.contains(o)).collect();
    bad.sort();
    bad.into_iter().map(|o| format!("the result has an instruction other readers don't understand ({o:?})")).collect()
}
