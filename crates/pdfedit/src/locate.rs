//! Finding text: a flat string per target (reading order, then drawing order)
//! with, for every character, the glyph that drew it.
use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

use crate::interp::Interpreted;
use crate::rules::Rule;

/// Separates the two views; never matched by a rule.
pub const SEP: &str = "\n\u{0}\n";

#[derive(Debug, Clone)]
pub struct Located {
    pub rule: usize,
    pub new: String,
    /// char index range in `Flat::chars`
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub struct Flat {
    pub chars: Vec<char>,
    /// glyph index for each char, None for inferred spaces and line breaks
    pub map: Vec<Option<usize>>,
    /// where the second view (drawing order) starts
    pub view2: usize,
    /// in the first view: where a row breaks into columns (a wide gap); a line
    /// for editing ends there, the search text does not
    pub breaks: Vec<usize>,
}

/// A gap wider than this many font sizes separates columns, not words.
pub const COLUMN_GAP: f64 = 2.0;

fn upright(g: &crate::interp::Glyph) -> bool {
    g.trm[0] > 0.0 && g.trm[1].abs() < 1e-6 && g.trm[2].abs() < 1e-6
}

impl Flat {
    pub fn text(&self, s: usize, e: usize) -> String {
        self.chars[s..e].iter().collect()
    }
}

fn top(it: &Interpreted, r: &crate::interp::Run) -> f64 {
    it.glyphs[r.start..r.end].iter().map(|g| g.y + 0.75 * g.size).fold(f64::MIN, f64::max)
}

fn push_glyph(it: &Interpreted, gi: usize, chars: &mut Vec<char>, map: &mut Vec<Option<usize>>) {
    for c in it.glyphs[gi].text.chars() {
        chars.push(c);
        map.push(Some(gi));
    }
}

/// Reading order: top to bottom, left to right (pdf-edit-engine's `_build_flat_string`).
fn geometric(it: &Interpreted, chars: &mut Vec<char>, map: &mut Vec<Option<usize>>, breaks: &mut Vec<usize>) {
    let mut runs: Vec<&crate::interp::Run> =
        it.runs.iter().filter(|r| it.glyphs[r.start..r.end].iter().any(|g| !g.text.is_empty())).collect();
    runs.sort_by(|a, b| {
        top(it, b).total_cmp(&top(it, a)).then(it.glyphs[a.start].x.total_cmp(&it.glyphs[b.start].x))
    });
    let mut prev: Option<(f64, f64, f64)> = None; // (top, end x, size)
    for r in runs {
        let g0 = &it.glyphs[r.start];
        let (t, x, size) = (top(it, r), g0.x, g0.size);
        if let Some((pt, pend, psize)) = prev {
            let threshold = (psize.min(size) * 0.5).max(2.0);
            if (pt - t).abs() <= threshold {
                if x - pend > (psize * 0.25).max(2.0) {
                    chars.push(' ');
                    map.push(None);
                }
                if upright(g0) && x - pend > COLUMN_GAP * psize.min(size).max(1.0) {
                    breaks.push(chars.len());
                }
            } else {
                chars.push('\n');
                map.push(None);
            }
        }
        for gi in r.start..r.end {
            // a wide gap inside one instruction (spacing in a TJ array) is a column break too
            if gi > r.start {
                let (p, g) = (&it.glyphs[gi - 1], &it.glyphs[gi]);
                if upright(p) && upright(g) && g.x - (p.x + p.width) > COLUMN_GAP * p.size.min(g.size).max(1.0) {
                    breaks.push(chars.len());
                }
            }
            push_glyph(it, gi, chars, map);
        }
        let last = &it.glyphs[r.end - 1];
        prev = Some((t, last.x + last.width, size));
    }
}

/// Drawing order, joining pieces whose first glyph starts where the previous
/// one ended in any direction (text drawn a glyph at a time along a slant).
fn drawing(it: &Interpreted, chars: &mut Vec<char>, map: &mut Vec<Option<usize>>) {
    let mut prev: Option<usize> = None;
    for r in &it.runs {
        if r.start == r.end {
            continue;
        }
        if let Some(p) = prev {
            let (pg, c0) = (&it.glyphs[p], &it.glyphs[r.start]);
            let dist = ((c0.x - pg.x).powi(2) + (c0.y - pg.y).powi(2)).sqrt();
            let (adv, fs) = (pg.width.max(0.0), pg.size.max(1.0));
            if dist <= adv * 1.25 + 0.15 * fs {
            } else if dist <= adv * 1.25 + 0.9 * fs {
                chars.push(' ');
                map.push(None);
            } else {
                chars.push('\n');
                map.push(None);
            }
        }
        for gi in r.start..r.end {
            push_glyph(it, gi, chars, map);
        }
        prev = Some(r.end - 1);
    }
}

pub fn flat(it: &Interpreted) -> Flat {
    let mut chars = Vec::new();
    let mut map = Vec::new();
    let mut breaks = Vec::new();
    geometric(it, &mut chars, &mut map, &mut breaks);
    for c in SEP.chars() {
        chars.push(c);
        map.push(None);
    }
    let view2 = chars.len();
    drawing(it, &mut chars, &mut map);
    Flat { chars, map, view2, breaks }
}

/// NFC search text with, per normalized char, the first and last original
/// index of the base+marks cluster it came from.
fn search_view(chars: &[char]) -> (String, Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut hay = String::new();
    let (mut first, mut last, mut byte_to_k) = (Vec::new(), Vec::new(), Vec::new());
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        i += 1;
        while i < chars.len() && canonical_combining_class(chars[i]) != 0 {
            i += 1;
        }
        let cluster: String = chars[start..i].iter().collect();
        for nch in cluster.nfc() {
            let k = first.len();
            for _ in 0..nch.len_utf8() {
                byte_to_k.push(k);
            }
            hay.push(nch);
            first.push(start);
            last.push(i - 1);
        }
    }
    byte_to_k.push(first.len());
    (hay, first, last, byte_to_k)
}

/// Every non-overlapping match of `rules` (earlier rule wins ties; a glyph is
/// matched at most once, reading order first).
pub fn find(it: &Interpreted, f: &Flat, rules: &[Rule]) -> Result<Vec<Located>, String> {
    let (hay, first, last, b2k) = search_view(&f.chars);
    let n = first.len();
    let mut found: Vec<(usize, usize, usize, String)> = Vec::new();
    for (ri, r) in rules.iter().enumerate() {
        for (s, e, new) in r.find_all(&hay)? {
            found.push((b2k[s], b2k[e], ri, new));
        }
    }
    found.sort_by_key(|x| (x.0, x.2));
    let flat1_len = f.view2 - SEP.chars().count();
    let mut out = Vec::new();
    let mut last_end = 0usize;
    let mut started = false;
    let mut claimed: HashSet<(usize, usize, Option<usize>)> = HashSet::new();
    for (ns, ne, ri, new) in found {
        if started && ns < last_end {
            continue;
        }
        let (o_start, o_end) = (first[ns], last[ne - 1] + 1);
        // never span the separator between the views
        if o_start < f.view2 && o_end > flat1_len {
            continue;
        }
        let starts_ok = ns == 0 || first[ns] != first[ns - 1];
        let ends_ok = ne == n || last[ne - 1] != last[ne];
        if !(starts_ok && ends_ok) {
            continue;
        }
        let keys: HashSet<_> = (o_start..o_end)
            .filter_map(|i| f.map[i])
            .map(|g| {
                let gl = &it.glyphs[g];
                (gl.op, gl.byte, gl.frag)
            })
            .collect();
        if keys.is_empty() || !keys.is_disjoint(&claimed) {
            continue;
        }
        claimed.extend(keys);
        out.push(Located { rule: ri, new, start: o_start, end: o_end });
        last_end = ne;
        started = true;
    }
    Ok(out)
}
