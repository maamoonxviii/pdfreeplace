//! What changed between two versions of a page, for the "Show changes" view.
//! Lines are paired by position and diffed letter by letter, so only letters
//! that really changed are boxed (text that just moved along its line isn't);
//! any other changed pixels are reported as "other". Boxes are fractions
//! (0..1) of the shown page, so they lay over a preview of any size.
use hayro::hayro_interpret::kurbo::Rect;

use crate::extract::{G, PageInfo};
use crate::{DELTA, LINE_PAD, Line, ZOOM, counterpart, draw, gray, lines};

const CELL: usize = 8;
const MIN_PIXELS: usize = 4;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// on the after page
    pub added: Vec<[f64; 4]>,
    /// on the before page
    pub removed: Vec<[f64; 4]>,
    /// on the after page
    pub other: Vec<[f64; 4]>,
}

fn boxes_for(l: &Line, gs: &[G], idx: &[usize]) -> Vec<Rect> {
    let mut idx: Vec<usize> = idx.iter().copied().filter(|&i| i < l.chars.len()).collect();
    idx.sort();
    let rect = |i: usize| l.chars[i].map(|g| gs[g].bbox);
    if l.dir != (100, 0) {
        return idx.into_iter().filter_map(rect).collect();
    }
    let mut out: Vec<Rect> = Vec::new();
    let mut prev: Option<usize> = None;
    for i in idx {
        if let Some(r) = rect(i) {
            match (prev, out.last_mut()) {
                (Some(p), Some(last)) if p + 1 == i => *last = last.union(r),
                _ => out.push(r),
            }
        }
        prev = Some(i);
    }
    out
}

/// Longest-common-subsequence diff: (a ranges changed, b ranges changed).
fn diff(a: &[char], b: &[char]) -> (Vec<usize>, Vec<usize>) {
    let (n, m) = (a.len(), b.len());
    let mut t = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let (mut da, mut db) = (Vec::new(), Vec::new());
    while i < n && j < m {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            da.push(i);
            i += 1;
        } else {
            db.push(j);
            j += 1;
        }
    }
    da.extend(i..n);
    db.extend(j..m);
    (da, db)
}

fn fractions(rs: &[Rect], p: &PageInfo) -> Vec<[f64; 4]> {
    rs.iter()
        .filter_map(|r| {
            let v = [r.x0 / p.width, r.y0 / p.height, r.x1 / p.width, r.y1 / p.height].map(|x| (x.clamp(0.0, 1.0) * 1e4).round() / 1e4);
            (v[0] < v[2] && v[1] < v[3]).then_some(v)
        })
        .collect()
}

pub fn page_changes(before: &[u8], after: &[u8], page: usize, password: Option<&str>) -> Result<Changes, String> {
    let (pa, pb) = (crate::extract::open(before, password)?, crate::extract::open(after, password)?);
    let (a, b) = (crate::extract::pages(&pa), crate::extract::pages(&pb));
    let (Some(x), Some(y)) = (a.get(page), b.get(page)) else { return Err(format!("no page {}", page + 1)) };
    let (lo, lt) = (lines(&x.glyphs), lines(&y.glyphs));
    let (mut added, mut removed, mut explained) = (Vec::new(), Vec::new(), Vec::new());
    for l in &lt {
        match counterpart(l, &lo) {
            None => added.extend(boxes_for(l, &y.glyphs, &(0..l.chars.len()).collect::<Vec<_>>())),
            Some(o) if o.text == l.text => {}
            Some(o) => {
                explained.extend(boxes_for(l, &y.glyphs, &(0..l.chars.len()).collect::<Vec<_>>()));
                explained.extend(boxes_for(o, &x.glyphs, &(0..o.chars.len()).collect::<Vec<_>>()));
                let (oc, lc): (Vec<char>, Vec<char>) = (o.text.chars().collect(), l.text.chars().collect());
                let (da, db) = diff(&oc, &lc);
                added.extend(boxes_for(l, &y.glyphs, &db));
                removed.extend(boxes_for(o, &x.glyphs, &da));
            }
        }
    }
    for l in &lo {
        if counterpart(l, &lt).is_none() {
            removed.extend(boxes_for(l, &x.glyphs, &(0..l.chars.len()).collect::<Vec<_>>()));
        }
    }
    explained.extend(added.iter().copied());
    explained.extend(removed.iter().copied());
    // other changed pixels, in cells of 8 px, grouped
    let mut other = Vec::new();
    if let (Some(ba), Some(bb)) = (draw(&pa, page), draw(&pb, page)) {
        if (ba.width, ba.height) != (bb.width, bb.height) {
            other.push(Rect::new(0.0, 0.0, y.width, y.height));
        } else {
            let (w, h) = (ba.width as usize, ba.height as usize);
            let (ga, gb) = (gray(&ba), gray(&bb));
            let mut ch: Vec<bool> = ga.iter().zip(&gb).map(|(p, q)| (p - q).abs() > DELTA).collect();
            let z = ZOOM as f64;
            for r in &explained {
                let r = r.inflate(LINE_PAD, LINE_PAD);
                for yy in ((r.y0 * z).max(0.0) as usize)..(((r.y1 * z) as usize + 1).min(h)) {
                    for xx in ((r.x0 * z).max(0.0) as usize)..(((r.x1 * z) as usize + 1).min(w)) {
                        ch[yy * w + xx] = false;
                    }
                }
            }
            let (gw, gh) = (w.div_ceil(CELL), h.div_ceil(CELL));
            let mut cells = vec![0usize; gw * gh];
            for (k, c) in ch.iter().enumerate() {
                if *c {
                    cells[(k / w / CELL) * gw + (k % w) / CELL] += 1;
                }
            }
            let mut seen = vec![false; cells.len()];
            for start in 0..cells.len() {
                if cells[start] == 0 || seen[start] {
                    continue;
                }
                let (mut stack, mut n, mut bx) = (vec![start], 0usize, [usize::MAX, usize::MAX, 0usize, 0usize]);
                seen[start] = true;
                while let Some(c) = stack.pop() {
                    n += cells[c];
                    let (cx, cy) = (c % gw, c / gw);
                    bx = [bx[0].min(cx), bx[1].min(cy), bx[2].max(cx), bx[3].max(cy)];
                    for dy in -1i64..=1 {
                        for dx in -1i64..=1 {
                            let (nx, ny) = (cx as i64 + dx, cy as i64 + dy);
                            if nx >= 0 && ny >= 0 && (nx as usize) < gw && (ny as usize) < gh {
                                let k = ny as usize * gw + nx as usize;
                                if cells[k] > 0 && !seen[k] {
                                    seen[k] = true;
                                    stack.push(k);
                                }
                            }
                        }
                    }
                }
                if n < MIN_PIXELS {
                    continue;
                }
                // tight pixel box inside the cells
                let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
                for yy in bx[1] * CELL..((bx[3] + 1) * CELL).min(h) {
                    for xx in bx[0] * CELL..((bx[2] + 1) * CELL).min(w) {
                        if ch[yy * w + xx] {
                            x0 = x0.min(xx);
                            y0 = y0.min(yy);
                            x1 = x1.max(xx);
                            y1 = y1.max(yy);
                        }
                    }
                }
                other.push(Rect::new(x0 as f64 / z, y0 as f64 / z, (x1 + 1) as f64 / z, (y1 + 1) as f64 / z));
            }
        }
    }
    Ok(Changes { added: fractions(&added, y), removed: fractions(&removed, x), other: fractions(&other, y) })
}
