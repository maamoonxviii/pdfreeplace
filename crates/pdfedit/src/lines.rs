//! The editable text lines of a page, for the editor. Lines come from the
//! same reading the replacement uses, so a clicked line maps exactly to the
//! glyphs an edit rewrites. Text inside a shared element (Form XObject) is
//! listed on every page that draws it; editing it changes all of them.
//!
//! Boxes are in "view space": points on the page as shown (rotation applied,
//! y down, origin top-left), the space the checker and the screen use.
use std::collections::HashMap;

use lopdf::content::Operation;
use lopdf::{Document, Object, ObjectId};

use crate::interp::{self, FontCache, Glyph, IDENTITY, Interpreted, Matrix, apply, mul};
use crate::locate::{self, Flat, SEP};
use crate::pdf;
use crate::targets::{self, Source, Target};

const DESCENT: f64 = 0.25;
const ASCENT: f64 = 0.75;
const MAX_PLACEMENTS: usize = 10_000;
const MAX_DEPTH: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// "{target}|{first glyph}|{last glyph}", glyph = "op.byte.frag"
    pub id: String,
    pub page: usize,
    pub target: String,
    pub text: String,
    /// view-space box on `page`
    pub rect: [f64; 4],
    /// font name without subset prefix
    pub font: String,
    /// "num.gen" of the font dictionary ("" when inline)
    pub font_key: String,
    /// size as drawn, in points
    pub size: f64,
    /// fill colour, RGB 0..1
    pub color: [f64; 3],
    /// every page the line is drawn on
    pub pages: Vec<usize>,
    /// page → view-space box of each placement on that page, in drawing order
    pub placements: HashMap<usize, Vec<[f64; 4]>>,
    /// baseline start on `page`, view space
    pub origin: [f64; 2],
    /// baseline direction on `page`, view space (unit)
    pub dir: [f64; 2],
}

/// User space → view space for a page, and the view size.
pub fn view_matrix(doc: &Document, page_id: ObjectId) -> (Matrix, f64, f64) {
    let inherited = |key: &[u8]| -> Option<Vec<f64>> {
        let mut id = Some(page_id);
        let mut hops = 0;
        while let Some(cur) = id {
            let d = doc.get_dictionary(cur).ok()?;
            if let Some(a) = pdf::get_array(doc, d, key) {
                let v = pdf::nums(doc, a);
                if v.len() == 4 {
                    return Some(v);
                }
            }
            id = d.get(b"Parent").ok().and_then(pdf::ref_id);
            hops += 1;
            if hops > 64 {
                break;
            }
        }
        None
    };
    let norm = |v: Vec<f64>| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])];
    let media = inherited(b"MediaBox").map(norm).unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let b = inherited(b"CropBox").map(norm).map(|c| [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])]).unwrap_or(media);
    let rot = {
        let mut id = Some(page_id);
        let mut r = 0i64;
        let mut hops = 0;
        while let Some(cur) = id {
            let Ok(d) = doc.get_dictionary(cur) else { break };
            if let Some(v) = pdf::get_num(doc, d, b"Rotate") {
                r = v as i64;
                break;
            }
            id = d.get(b"Parent").ok().and_then(pdf::ref_id);
            // a damaged page tree can point back at itself
            hops += 1;
            if hops > 64 {
                break;
            }
        }
        r.rem_euclid(360)
    };
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    // unrotated, y down
    let base: Matrix = [1.0, 0.0, 0.0, -1.0, -b[0], b[3]];
    let (rm, vw, vh): (Matrix, f64, f64) = match rot {
        90 => ([0.0, 1.0, -1.0, 0.0, h, 0.0], h, w),
        180 => ([-1.0, 0.0, 0.0, -1.0, w, h], w, h),
        270 => ([0.0, -1.0, 1.0, 0.0, 0.0, w], h, w),
        _ => (IDENTITY, w, h),
    };
    (mul(&base, &rm), vw, vh)
}

/// Where each Form XObject is drawn: form → [(page, form space → user space)].
pub fn form_placements(doc: &Document, first: usize) -> HashMap<ObjectId, Vec<(usize, Matrix)>> {
    let mut out: HashMap<ObjectId, Vec<(usize, Matrix)>> = HashMap::new();
    let mut parsed: HashMap<ObjectId, Vec<Operation>> = HashMap::new();
    let mut budget = MAX_PLACEMENTS;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let head = first.min(pages.len().saturating_sub(1));
    let mut order: Vec<usize> = vec![head];
    order.extend((0..pages.len()).filter(|&i| i != head));
    #[allow(clippy::too_many_arguments)]
    fn walk(
        doc: &Document,
        ops: &[Operation],
        res: Option<&lopdf::Dictionary>,
        ctm0: Matrix,
        page: usize,
        path: &mut Vec<ObjectId>,
        out: &mut HashMap<ObjectId, Vec<(usize, Matrix)>>,
        parsed: &mut HashMap<ObjectId, Vec<Operation>>,
        budget: &mut usize,
    ) {
        if path.len() > MAX_DEPTH {
            return;
        }
        let xobjs = res.and_then(|r| pdf::get_dict(doc, r, b"XObject"));
        let mut ctm = ctm0;
        let mut stack = Vec::new();
        for op in ops {
            if *budget == 0 {
                return;
            }
            match op.operator.as_str() {
                "q" => stack.push(ctm),
                "Q" => ctm = stack.pop().unwrap_or(ctm),
                "cm" => {
                    let v: Vec<f64> = op.operands.iter().filter_map(pdf::num).collect();
                    if v.len() == 6 {
                        ctm = mul(&[v[0], v[1], v[2], v[3], v[4], v[5]], &ctm);
                    }
                }
                "Do" => {
                    let (Some(Object::Name(n)), Some(x)) = (op.operands.first(), xobjs) else { continue };
                    let Some(id) = x.get(n).ok().and_then(pdf::ref_id) else { continue };
                    let Ok(Object::Stream(s)) = doc.get_object(id) else { continue };
                    if pdf::get_name(doc, &s.dict, b"Subtype") != Some(b"Form") || path.contains(&id) {
                        continue;
                    }
                    *budget -= 1;
                    let fm = pdf::get_array(doc, &s.dict, b"Matrix").map(|a| pdf::nums(doc, a)).filter(|v| v.len() == 6);
                    let fm: Matrix = fm.map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]]).unwrap_or(IDENTITY);
                    let m = mul(&fm, &ctm);
                    out.entry(id).or_default().push((page, m));
                    let sub_ops = parsed
                        .entry(id)
                        .or_insert_with(|| {
                            let data = crate::pdf::decoded(s);
                            lopdf::content::Content::decode(&data).map(|c| c.operations).unwrap_or_default()
                        })
                        .clone();
                    let sub_res = pdf::get_dict(doc, &s.dict, b"Resources").or(res);
                    path.push(id);
                    walk(doc, &sub_ops, sub_res, m, page, path, out, parsed, budget);
                    path.pop();
                }
                _ => {}
            }
        }
    }
    for i in order {
        let Some(&pid) = pages.get(i) else { continue };
        let ops = lopdf::content::Content::decode(&crate::pdf::page_content(doc, pid)).map(|c| c.operations).unwrap_or_default();
        let res = targets::page_resources(doc, pid);
        walk(doc, &ops, res.as_ref(), IDENTITY, i, &mut Vec::new(), &mut out, &mut parsed, &mut budget);
    }
    out
}

pub fn glyph_key(g: &Glyph) -> String {
    format!("{}.{}.{}", g.op, g.byte, g.frag.map(|f| f.to_string()).unwrap_or("-".into()))
}

/// `[start, end)` of each reading-order line in `f` (outer whitespace trimmed,
/// lines without a glyph skipped).
pub fn spans(f: &Flat) -> Vec<(usize, usize)> {
    let end = f.view2 - SEP.chars().count();
    let mut out = Vec::new();
    let mut start = 0;
    while start <= end {
        // a line ends at the row's end or at a column gap
        let stop = (start..end).find(|&i| f.chars[i] == '\n' || (i > start && f.breaks.binary_search(&i).is_ok())).unwrap_or(end);
        let (mut lo, mut hi) = (start, stop);
        while lo < hi && f.chars[lo].is_whitespace() {
            lo += 1;
        }
        while hi > lo && f.chars[hi - 1].is_whitespace() {
            hi -= 1;
        }
        if (lo..hi).any(|i| f.map[i].is_some()) {
            out.push((lo, hi));
        }
        start = if stop < end && f.chars[stop] != '\n' { stop } else { stop + 1 };
    }
    out
}

fn rgb(fill: &[f64]) -> [f64; 3] {
    let c = |v: f64| (v.clamp(0.0, 1.0) * 1e4).round() / 1e4;
    match fill.len() {
        1 => [c(fill[0]); 3],
        3 => [c(fill[0]), c(fill[1]), c(fill[2])],
        4 => {
            let (cy, m, y, k) = (fill[0], fill[1], fill[2], fill[3]);
            [c((1.0 - cy) * (1.0 - k)), c((1.0 - m) * (1.0 - k)), c((1.0 - y) * (1.0 - k))]
        }
        _ => [0.0; 3],
    }
}

/// Box over every glyph (descent to ascent), mapped by `m`.
fn glyph_box(gs: &[&Glyph], m: &Matrix) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for g in gs {
        let (ux, uy) = g.dir();
        let (nx, ny) = (-uy, ux);
        for along in [0.0, g.width.max(0.0)] {
            for up in [-DESCENT * g.size, ASCENT * g.size] {
                let (x, y) = apply(m, g.x + ux * along + nx * up, g.y + uy * along + ny * up);
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
        }
    }
    b.map(|v| (v * 1000.0).round() / 1000.0)
}

pub(crate) struct Read {
    pub target: Target,
    pub ops: Vec<Operation>,
    pub it: Interpreted,
    pub flat: Flat,
}

pub(crate) fn read(doc: &Document, t: Target, cache: &mut FontCache) -> Option<Read> {
    let ops = t.operations(doc).ok()?;
    let it = interp::interpret(doc, &ops, t.resources.as_ref(), cache, IDENTITY);
    let flat = locate::flat(&it);
    Some(Read { target: t, ops, it, flat })
}

fn font_key_of(t: &Target, doc: &Document, res_name: &[u8]) -> String {
    t.resources
        .as_ref()
        .and_then(|r| pdf::get_dict(doc, r, b"Font"))
        .and_then(|f| f.get(res_name).ok())
        .and_then(pdf::ref_id)
        .map(|(n, g)| format!("{n}.{g}"))
        .unwrap_or_default()
}

fn lines_of(doc: &Document, r: &Read, where_: &[(usize, Matrix)], on: &[usize], views: &mut HashMap<usize, (Matrix, f64, f64)>) -> Vec<Line> {
    let pages_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut per_page: HashMap<usize, Vec<Matrix>> = HashMap::new();
    for (p, m) in where_ {
        per_page.entry(*p).or_default().push(*m);
    }
    let mut pages: Vec<usize> = per_page.keys().copied().collect();
    pages.sort();
    let mut out = Vec::new();
    for (lo, hi) in spans(&r.flat) {
        let gl: Vec<usize> = {
            let mut v: Vec<usize> = Vec::new();
            for i in lo..hi {
                if let Some(g) = r.flat.map[i] {
                    if v.last() != Some(&g) {
                        v.push(g);
                    }
                }
            }
            v
        };
        let glyphs: Vec<&Glyph> = gl.iter().map(|&g| &r.it.glyphs[g]).collect();
        let (g0, gn) = (glyphs[0], glyphs[glyphs.len() - 1]);
        let mut placements: HashMap<usize, Vec<[f64; 4]>> = HashMap::new();
        for &p in &pages {
            let view = *views.entry(p).or_insert_with(|| view_matrix(doc, pages_ids[p]));
            for m in &per_page[&p] {
                placements.entry(p).or_default().push(glyph_box(&glyphs, &mul(m, &view.0)));
            }
        }
        for &p in on {
            let Some(boxes) = placements.get(&p) else { continue };
            let (vm, vw, vh) = views[&p];
            let rect = boxes[0];
            // off the visible page
            if rect[2] <= 0.0 || rect[3] <= 0.0 || rect[0] >= vw || rect[1] >= vh {
                continue;
            }
            let m = mul(&per_page[&p][0], &vm);
            let (ox, oy) = apply(&m, g0.x, g0.y);
            let (ex, ey) = apply(&m, gn.end().0, gn.end().1);
            let n = ((ex - ox).powi(2) + (ey - oy).powi(2)).sqrt();
            let dir = if n > 1e-6 { [(ex - ox) / n, (ey - oy) / n] } else {
                let (dx, dy) = g0.dir();
                let (a, b) = (dx * m[0] + dy * m[2], dx * m[1] + dy * m[3]);
                let k = (a * a + b * b).sqrt().max(1e-9);
                [a / k, b / k]
            };
            let scale = (m[0] * m[3] - m[1] * m[2]).abs().sqrt();
            let font = r.it.fonts.get(&g0.font).map(|f| f.ps_name().to_string()).unwrap_or_default();
            out.push(Line {
                id: format!("{}|{}|{}", r.target.label, glyph_key(g0), glyph_key(gn)),
                page: p,
                target: r.target.label.clone(),
                text: r.flat.text(lo, hi),
                rect,
                font,
                font_key: font_key_of(&r.target, doc, &g0.font),
                size: (g0.size * scale * 100.0).round() / 100.0,
                color: rgb(&g0.fill),
                pages: pages.clone(),
                placements: placements.clone(),
                origin: [(ox * 1000.0).round() / 1000.0, (oy * 1000.0).round() / 1000.0],
                dir: [(dir[0] * 1e6).round() / 1e6, (dir[1] * 1e6).round() / 1e6],
            });
        }
    }
    out
}

fn where_of(t: &Target, placements: &HashMap<ObjectId, Vec<(usize, Matrix)>>) -> Vec<(usize, Matrix)> {
    match t.source {
        Source::Page(_) => vec![(t.page, IDENTITY)],
        Source::Stream(id) => placements.get(&id).cloned().unwrap_or_default(),
    }
}

/// The editable lines drawn on `page` (0-based). Form fields and comments
/// (annotation appearances) aren't listed.
pub fn page_lines(doc: &Document, page: usize) -> Result<Vec<Line>, String> {
    let n = doc.get_pages().len();
    if page >= n {
        return Err(format!("no page {}", page + 1));
    }
    let placements = form_placements(doc, page);
    let mut cache = FontCache::default();
    let mut views = HashMap::new();
    let mut out = Vec::new();
    for t in targets::targets(doc) {
        if t.label.contains("annotation") {
            continue;
        }
        if matches!(t.source, Source::Page(_)) && t.page != page {
            continue;
        }
        let w = where_of(&t, &placements);
        if !w.iter().any(|(p, _)| *p == page) {
            continue;
        }
        if let Some(r) = read(doc, t, &mut cache) {
            out.extend(lines_of(doc, &r, &w, &[page], &mut views));
        }
    }
    Ok(out)
}

/// The lines with these ids, each as listed on the first page it is drawn on.
pub fn lines_by_id(doc: &Document, ids: &[String]) -> HashMap<String, Line> {
    let labels: std::collections::HashSet<&str> = ids.iter().filter_map(|i| i.split('|').next()).collect();
    let first = labels
        .iter()
        .filter_map(|l| l.strip_prefix("page ").and_then(|r| r.split(' ').next()).and_then(|n| n.parse::<usize>().ok()))
        .min()
        .map(|n| n.saturating_sub(1))
        .unwrap_or(0);
    let placements = form_placements(doc, first);
    let mut cache = FontCache::default();
    let mut views = HashMap::new();
    let mut found = HashMap::new();
    for t in targets::targets(doc) {
        if !labels.contains(t.label.as_str()) || t.label.contains("annotation") {
            continue;
        }
        let w = where_of(&t, &placements);
        let mut on: Vec<usize> = w.iter().map(|(p, _)| *p).collect();
        on.sort();
        on.dedup();
        if let Some(r) = read(doc, t, &mut cache) {
            for l in lines_of(doc, &r, &w, &on, &mut views) {
                if ids.contains(&l.id) {
                    found.entry(l.id.clone()).or_insert(l);
                }
            }
        }
    }
    found
}
