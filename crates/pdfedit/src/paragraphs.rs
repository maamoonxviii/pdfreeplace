//! Retyping whole paragraphs, re-wrapped within their own width, every word in
//! its own style (font, size, colour, spacing, rise, render mode): unchanged
//! characters keep theirs, new ones take the style of the one before. Lines
//! are broken no wider than the paragraph was and aligned like it (left,
//! centre, right or justified), at the original first baseline and spacing.
//! Letters a font lacks come from the same font on the device, shape-checked.
use std::collections::HashMap;

use lopdf::content::Operation;
use lopdf::{Document, Object, StringFormat};

use crate::font::Font;
use crate::interp::{FontCache, IDENTITY, Matrix, apply, invert, mul};
use crate::lines::{Line, glyph_key, page_lines, spans, view_matrix};
use crate::relocate::{State, states};
use crate::replace::{FontSource, LineEdit, Options, edit_lines};

pub const SPLIT: &str = "this paragraph is drawn in pieces that can't be re-wrapped together";
pub const STALE: &str = "This paragraph changed since the editor loaded it. Reload the editor.";

#[derive(Debug, Clone, PartialEq)]
pub struct Para {
    /// "s|page|first line id|n|hash"
    pub id: String,
    pub page: usize,
    pub line_ids: Vec<String>,
    /// lines joined with "\n"
    pub text: String,
    /// view space
    pub rect: [f64; 4],
    pub lines: usize,
    /// "left" | "center" | "right" | "justify"
    pub align: String,
    pub size: f64,
}

fn level(l: &Line) -> bool {
    let (w, h) = (l.rect[2] - l.rect[0], l.rect[3] - l.rect[1]);
    (l.dir[0] - 1.0).abs() < 1e-3 && l.dir[1].abs() < 1e-3 && h <= 1.7 * l.size.max(1.0) && w > h
}

fn hash(s: &str) -> String {
    // FNV-1a: stable, enough to notice a changed paragraph
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:010x}", h & 0xff_ffff_ffff)
}

fn alignment(rects: &[[f64; 4]]) -> String {
    let same = |v: &[f64]| v.iter().cloned().fold(f64::MIN, f64::max) - v.iter().cloned().fold(f64::MAX, f64::min) <= 1.5;
    let lefts: Vec<f64> = rects.iter().map(|r| r[0]).collect();
    let rights: Vec<f64> = rects.iter().map(|r| r[2]).collect();
    let centers: Vec<f64> = rects.iter().map(|r| (r[0] + r[2]) / 2.0).collect();
    if same(&lefts) {
        let body = &rights[..rights.len() - 1];
        let maxb = body.iter().cloned().fold(f64::MIN, f64::max);
        return if body.len() >= 2 && same(body) && rights[rights.len() - 1] < maxb - 3.0 { "justify" } else { "left" }.into();
    }
    if same(&centers) {
        return "center".into();
    }
    if same(&rights) {
        return "right".into();
    }
    "left".into()
}

/// Groups of two or more level lines on `page` that read as one paragraph.
pub fn paragraphs(doc: &Document, page: usize) -> Result<Vec<Para>, String> {
    let label = format!("page {}", page + 1);
    let mut lines: Vec<Line> = page_lines(doc, page)?.into_iter().filter(|l| l.target == label && level(l) && !l.text.trim().is_empty()).collect();
    lines.sort_by(|a, b| a.origin[1].total_cmp(&b.origin[1]).then(a.origin[0].total_cmp(&b.origin[0])));
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for l in lines {
        if let Some(g) = groups.last_mut() {
            let last = &g[g.len() - 1];
            let size = last.size.max(l.size).max(1.0);
            let gap = l.origin[1] - last.origin[1];
            let mut ok = (0.9 * size..=1.9 * size).contains(&gap) && (l.size - last.size).abs() <= 0.35 * size;
            if ok && g.len() > 1 {
                let first_gap = g[1].origin[1] - g[0].origin[1];
                ok = (gap - first_gap).abs() <= 0.15 * first_gap + 0.5;
            }
            if ok {
                let (r0, r1) = (last.rect, l.rect);
                ok = (r0[0] - r1[0]).abs() <= 2.0 || ((r0[0] + r0[2]) - (r1[0] + r1[2])).abs() <= 4.0 || (r0[2] - r1[2]).abs() <= 2.0;
            }
            if ok {
                g.push(l);
                continue;
            }
        }
        groups.push(vec![l]);
    }
    Ok(groups
        .into_iter()
        .filter(|g| g.len() >= 2)
        .map(|g| {
            let rects: Vec<[f64; 4]> = g.iter().map(|l| l.rect).collect();
            let rect = rects.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])]);
            let text = g.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
            Para {
                id: format!("s|{page}|{}|{}|{}", g[0].id, g.len(), hash(&text)),
                page,
                line_ids: g.iter().map(|l| l.id.clone()).collect(),
                text,
                rect,
                lines: g.len(),
                align: alignment(&rects),
                size: (g.iter().map(|l| l.size).sum::<f64>() / g.len() as f64 * 100.0).round() / 100.0,
            }
        })
        .collect())
}

fn fmt_ops(ops: &[Operation]) -> String {
    ops.iter().map(|o| format!("{}{:?}", o.operator, o.operands)).collect()
}

fn style_key(s: &State) -> String {
    format!(
        "{:?}|{:.3}|{:.3}|{:.3}|{:.3}|{:.3}|{}|{}|{}|{:.4?}",
        s_font(s),
        s_get(s, "size"),
        s_get(s, "tc"),
        s_get(s, "tw"),
        s_get(s, "tz"),
        s_get(s, "ts"),
        s.tr_value(),
        fmt_ops(s.fill_ops()),
        fmt_ops(s.stroke_ops()),
        s.tm_value()
    )
}

fn ctx_key(s: &State) -> String {
    format!("{:.4?}|{:?}|{}|{}", s.ctm_value(), s.gs_value(), s.clips_value().len(), fmt_ops(s.oc_value()))
}

fn s_font(s: &State) -> Option<Vec<u8>> {
    match s.font_value() {
        Some(Object::Name(n)) => Some(n.clone()),
        _ => None,
    }
}

fn s_get(s: &State, k: &str) -> f64 {
    s.num(k)
}

/// Longest-common-subsequence alignment: for each char of `b`, the index in `a`
/// it keeps (Some) — or where it was inserted/replaced (the paired old index, if any).
fn align(a: &[char], b: &[char]) -> Vec<(bool, Option<usize>)> {
    let (n, m) = (a.len(), b.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(m);
    // pending deletions pair with following insertions as replacements
    let mut deleted: Vec<usize> = Vec::new();
    while j < m {
        if i < n && a[i] == b[j] {
            out.push((true, Some(i)));
            deleted.clear();
            i += 1;
            j += 1;
        } else if i < n && t[i + 1][j] >= t[i][j + 1] {
            deleted.push(i);
            i += 1;
        } else {
            let paired = if deleted.is_empty() { None } else { Some(deleted.remove(0)) };
            out.push((false, paired));
            j += 1;
        }
    }
    out
}

struct Run {
    style: usize,
    text: String,
    bytes: Vec<u8>,
    width: f64,
}

pub struct Rewrapped {
    /// lines of the old paragraph and their texts (all deleted)
    pub old_lines: Vec<(usize, [f64; 4], String)>,
    /// where the new paragraph may be drawn (view space)
    pub region: [f64; 4],
    pub new_lines: usize,
}

/// Replace paragraph `para_id` (reading `old`) with `new`, re-wrapped.
pub fn rewrap(doc: &mut Document, para_id: &str, old: &str, new: &str, source: &dyn FontSource) -> Result<Rewrapped, String> {
    let page: usize = para_id.split('|').nth(1).and_then(|p| p.parse().ok()).ok_or(STALE)?;
    let para = paragraphs(doc, page)?.into_iter().find(|p| p.id == para_id).ok_or(STALE)?;
    if para.text != old {
        return Err(STALE.into());
    }
    let label = format!("page {}", page + 1);
    let target = crate::targets::targets(doc).into_iter().find(|t| t.label == label).ok_or(STALE)?;
    let mut cache = FontCache::default();
    let r = crate::lines::read(doc, target, &mut cache).ok_or(STALE)?;
    let st = states(&r.ops);
    // the paragraph glyph by glyph, with styles
    let mut styles: Vec<State> = Vec::new();
    let mut style_ix: HashMap<String, usize> = HashMap::new();
    let mut styled: Vec<(char, Option<usize>)> = Vec::new();
    let mut origins: Vec<(f64, f64)> = Vec::new();
    let mut ctx: Option<(String, State)> = None;
    let line_spans = spans(&r.flat);
    for (k, lid) in para.line_ids.iter().enumerate() {
        let mut parts = lid.rsplitn(3, '|');
        let (k1, k0) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let (lo, hi) = *line_spans
            .iter()
            .find(|&&(lo, hi)| {
                let gl: Vec<usize> = (lo..hi).filter_map(|i| r.flat.map[i]).collect();
                !gl.is_empty() && glyph_key(&r.it.glyphs[gl[0]]) == k0 && glyph_key(&r.it.glyphs[*gl.last().unwrap()]) == k1
            })
            .ok_or(STALE)?;
        let g0 = r.flat.map[lo..hi].iter().flatten().next().copied().ok_or(STALE)?;
        origins.push((r.it.glyphs[g0].x, r.it.glyphs[g0].y));
        let mut prev = None;
        for i in lo..hi {
            match r.flat.map[i] {
                None => styled.push((r.flat.chars[i], prev)),
                Some(g) => {
                    let s = st.get(&r.it.glyphs[g].op).ok_or(SPLIT)?;
                    let ck = ctx_key(s);
                    match &ctx {
                        None => ctx = Some((ck, s.clone())),
                        Some((c, _)) if *c != ck => return Err(SPLIT.into()),
                        _ => {}
                    }
                    let sk = style_key(s);
                    let ix = *style_ix.entry(sk).or_insert_with(|| {
                        styles.push(s.clone());
                        styles.len() - 1
                    });
                    prev = Some(ix);
                    styled.push((r.flat.chars[i], prev));
                }
            }
        }
        if k + 1 < para.line_ids.len() {
            styled.push((' ', prev));
        }
    }
    let (_, ctx) = ctx.ok_or(STALE)?;
    let old_text: Vec<char> = styled.iter().map(|(c, _)| *c).collect();
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm(&old_text.iter().collect::<String>()) != norm(old) {
        return Err(STALE.into());
    }
    let new_text: Vec<char> = norm(new).chars().collect();
    let first = styled.iter().find_map(|(_, s)| *s).ok_or(STALE)?;
    let mut out: Vec<(char, usize)> = Vec::new();
    for (j, (kept, from)) in align(&old_text, &new_text).into_iter().enumerate() {
        let s = if kept || from.is_some() { from.and_then(|i| styled[i].1) } else { None };
        let s = s.or_else(|| out.last().map(|o| o.1)).unwrap_or(first);
        out.push((new_text[j], s));
    }
    // the old lines go first (their extents measured before)
    let (vm, _, _) = view_matrix(doc, doc.get_pages()[&(page as u32 + 1)]);
    let lines = crate::lines::lines_by_id(doc, &para.line_ids);
    let old_lines: Vec<(usize, [f64; 4], String)> = para.line_ids.iter().filter_map(|i| lines.get(i)).map(|l| (page, l.rect, l.text.clone())).collect();
    let edits: Vec<LineEdit> = para.line_ids.iter().zip(para.text.split('\n')).map(|(i, t)| LineEdit { line_id: i.clone(), old: t.into(), new: String::new() }).collect();
    let done = edit_lines(doc, &edits, &Options::default(), source).map_err(|e| e.to_string())?;
    if let Some(e) = done.iter().find(|e| !e.success) {
        return Err(format!("the old lines could not be taken out ({})", e.warnings.join("; ")));
    }
    // fonts (by resource name) after the deletion; letters added when missing
    let res_fonts = crate::targets::targets(doc)
        .into_iter()
        .find(|t| t.label == label)
        .and_then(|t| t.resources)
        .and_then(|r| crate::pdf::get_dict(doc, &r, b"Font").cloned())
        .ok_or("the page's fonts can't be read")?;
    let mut fonts: HashMap<usize, Font> = HashMap::new();
    let font_obj = |s: &State| -> Result<Object, String> {
        let name = s_font(s).ok_or("a style of this paragraph has no font")?;
        res_fonts.get(&name).cloned().map_err(|_| "a font of this paragraph is missing".to_string())
    };
    // words (with the space after them) as styled runs
    let mut words: Vec<Vec<Run>> = vec![vec![]];
    for (ch, s) in &out {
        if *ch == ' ' {
            words.last_mut().unwrap().push(Run { style: *s, text: " ".into(), bytes: vec![], width: 0.0 });
            words.push(vec![]);
            continue;
        }
        let cur = words.last_mut().unwrap();
        match cur.last_mut() {
            Some(r) if r.style == *s && r.text != " " => r.text.push(*ch),
            _ => cur.push(Run { style: *s, text: ch.to_string(), bytes: vec![], width: 0.0 }),
        }
    }
    words.retain(|w| !w.is_empty());
    for w in words.iter_mut() {
        for run in w.iter_mut() {
            let s = &styles[run.style];
            if !fonts.contains_key(&run.style) {
                let o = font_obj(s)?;
                fonts.insert(run.style, Font::load(doc, &o).ok_or("a font of this paragraph can't be read")?);
            }
            let bytes = match fonts[&run.style].encode(&run.text) {
                Ok(b) => b,
                Err(missing) => {
                    crate::extend::extend(doc, &fonts[&run.style], &missing, source)?;
                    let o = font_obj(s)?;
                    let f = Font::load(doc, &o).ok_or("a font of this paragraph can't be read")?;
                    let b = f.encode(&run.text).map_err(|still| format!("letters could not be added to the font {} (for {:?})", f.ps_name(), still.iter().collect::<String>()))?;
                    // every style sharing this font sees the new letters
                    for (k, v) in fonts.iter_mut() {
                        if s_font(&styles[*k]) == s_font(s) {
                            *v = f.clone();
                        }
                    }
                    fonts.insert(run.style, f);
                    b
                }
            };
            let f = &fonts[&run.style];
            let codes = f.codes(&bytes);
            let adv: f64 = codes.iter().map(|c| f.width(c) / 1000.0).sum();
            let spaces = codes.iter().filter(|c| c.len == 1 && c.code == 32).count() as f64;
            let w = (adv * s.num("size") + s.num("tc") * codes.len() as f64 + s.num("tw") * spaces) * s.num("tz") / 100.0;
            let tm = s.tm_value();
            let ctm = s.ctm_value();
            let scale = ((tm[0] * ctm[0] + tm[1] * ctm[2]).powi(2) + (tm[0] * ctm[1] + tm[1] * ctm[3]).powi(2)).sqrt();
            run.width = w * scale;
            run.bytes = bytes;
        }
    }
    // the original extent, in user space
    let to_user = invert(&vm).unwrap_or(IDENTITY);
    let (mut left, mut right) = (f64::MAX, f64::MIN);
    for (_, r, _) in &old_lines {
        for (x, y) in [(r[0], r[1]), (r[2], r[3])] {
            let (ux, _) = apply(&to_user, x, y);
            left = left.min(ux);
            right = right.max(ux);
        }
    }
    let avail = right - left + 0.5;
    // greedy line breaking
    let mut new_lines: Vec<Vec<Run>> = vec![vec![]];
    let mut width = 0.0;
    for w in words {
        let ww: f64 = w.iter().filter(|r| r.text != " ").map(|r| r.width).sum();
        let sp: f64 = w.iter().filter(|r| r.text == " ").map(|r| r.width).sum();
        if !new_lines.last().unwrap().is_empty() && width + ww > avail {
            let cur = new_lines.last_mut().unwrap();
            while cur.last().is_some_and(|r| r.text == " ") {
                cur.pop();
            }
            new_lines.push(vec![]);
            width = 0.0;
        }
        new_lines.last_mut().unwrap().extend(w);
        width += ww + sp;
    }
    let cur = new_lines.last_mut().unwrap();
    while cur.last().is_some_and(|r| r.text == " ") {
        cur.pop();
    }
    let n = origins.len().max(2) - 1;
    let step = ((origins[origins.len() - 1].0 - origins[0].0) / n as f64, (origins[origins.len() - 1].1 - origins[0].1) / n as f64);
    let ops = emit(&new_lines, origins[0], step, &styles, &ctx, &para.align, left, right);
    crate::relocate::append_to_target(doc, &label, ops, None)?;
    let lh = (step.1.abs()).max(para.size * 1.2);
    let n_new = new_lines.len();
    let grow = (n_new.max(para.lines)) as f64 * lh;
    let region = [para.rect[0] - 2.0, para.rect[1] - 2.0, para.rect[2] + 2.0, (para.rect[1] + grow + 0.4 * para.size).max(para.rect[3]) + 2.0];
    Ok(Rewrapped { old_lines, region, new_lines: n_new })
}

#[allow(clippy::too_many_arguments)]
fn emit(lines: &[Vec<Run>], origin0: (f64, f64), step: (f64, f64), styles: &[State], ctx: &State, align: &str, left: f64, right: f64) -> Vec<Operation> {
    let real = |v: f64| Object::Real((v * 1e6).round() / 1e6);
    let ctm = ctx.ctm_value();
    let mut out = vec![Operation::new("q", vec![]), Operation::new("cm", ctm.iter().map(|v| real(*v)).collect())];
    for g in ctx.gs_value() {
        out.push(Operation::new("gs", vec![g.clone()]));
    }
    out.extend(ctx.oc_value().iter().cloned());
    let inv = invert(&ctm).unwrap_or(IDENTITY);
    for (k, runs) in lines.iter().enumerate() {
        if runs.is_empty() {
            continue;
        }
        let natural: f64 = runs.iter().map(|r| r.width).sum();
        let base_y = origin0.1 + step.1 * k as f64;
        let x = match align {
            "center" => (left + right) / 2.0 - natural / 2.0,
            "right" => right - natural,
            _ => left,
        };
        let last = k + 1 == lines.len();
        let n_spaces = runs.iter().filter(|r| r.text == " ").count();
        let extra = if align == "justify" && !last && n_spaces > 0 { right - left - natural } else { 0.0 };
        out.push(Operation::new("BT", vec![]));
        let mut prev: Option<usize> = None;
        for r in runs {
            let s = &styles[r.style];
            if prev != Some(r.style) {
                if let Some(Object::Name(n)) = s.font_value() {
                    out.push(Operation::new("Tf", vec![Object::Name(n.clone()), real(s.num("size"))]));
                }
                out.push(Operation::new("Tc", vec![real(s.num("tc"))]));
                out.push(Operation::new("Tw", vec![real(s.num("tw"))]));
                out.push(Operation::new("Tz", vec![real(s.num("tz"))]));
                out.push(Operation::new("TL", vec![real(s.num("tl"))]));
                out.push(Operation::new("Ts", vec![real(s.num("ts"))]));
                out.push(Operation::new("Tr", vec![Object::Integer(s.tr_value())]));
                if s.fill_ops().is_empty() {
                    out.push(Operation::new("g", vec![Object::Integer(0)]));
                } else {
                    out.extend(s.fill_ops().iter().cloned());
                }
                if s.stroke_ops().is_empty() {
                    out.push(Operation::new("G", vec![Object::Integer(0)]));
                } else {
                    out.extend(s.stroke_ops().iter().cloned());
                }
                if prev.is_none() {
                    let tm = s.tm_value();
                    let (px, py) = apply(&inv, x, base_y);
                    let ts = s.num("ts");
                    out.push(Operation::new("Tm", [tm[0], tm[1], tm[2], tm[3], px - ts * tm[2], py - ts * tm[3]].iter().map(|v| real(*v)).collect()));
                }
                prev = Some(r.style);
            }
            if r.text == " " && extra != 0.0 {
                let tm = s.tm_value();
                let scale = ((tm[0] * ctm[0] + tm[1] * ctm[2]).powi(2) + (tm[0] * ctm[1] + tm[1] * ctm[3]).powi(2)).sqrt() * s.num("size") * s.num("tz") / 100.0;
                let adj = if scale != 0.0 { -(extra / n_spaces as f64) / scale * 1000.0 } else { 0.0 };
                out.push(Operation::new("TJ", vec![Object::Array(vec![Object::String(r.bytes.clone(), StringFormat::Hexadecimal), real(adj)])]));
            } else {
                out.push(Operation::new("Tj", vec![Object::String(r.bytes.clone(), StringFormat::Hexadecimal)]));
            }
        }
        out.push(Operation::new("ET", vec![]));
    }
    for _ in ctx.oc_value() {
        out.push(Operation::new("EMC", vec![]));
    }
    out.push(Operation::new("Q", vec![]));
    let _ = mul(&IDENTITY, &IDENTITY);
    let _: Matrix = IDENTITY;
    out
}
