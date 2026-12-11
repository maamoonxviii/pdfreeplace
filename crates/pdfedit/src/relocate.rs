//! Moving, resizing and recolouring existing lines by replaying their own
//! drawing instructions: the line is deleted in place and its show-text
//! operators are drawn again at the end of the same content (the page, or the
//! shared element), each with the exact text state, colours, graphics state,
//! clips and optional-content wrapper it had, under one extra transform G.
//! Glyph codes, fonts, kerning, spacing, scaling, rise and render mode are the
//! original ones, so mixed styles, outlined or invisible text and stretched,
//! slanted or turned text all move unchanged.
use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, ObjectId};

use crate::interp::{FontCache, IDENTITY, Matrix, apply, invert, mul};
use crate::lines::{Line, glyph_key, spans, view_matrix};
use crate::pdf;
use crate::replace::EditError;
use crate::targets::{Source, Target};

pub const INTERLEAVED: &str = "this line is drawn together with other text, so it can't be moved on its own";
pub const VERTICAL: &str = "this line is set in vertical writing, which can't be moved yet";
pub const UNREAD: &str = "the drawing instructions of this line couldn't be read, so it can't be moved";

const SHOW: [&str; 4] = ["Tj", "TJ", "'", "\""];
const TEXT_OPS: [&str; 23] =
    ["Td", "TD", "T*", "Tm", "Tf", "Tc", "Tw", "Tz", "TL", "Ts", "Tr", "cs", "sc", "scn", "g", "rg", "k", "CS", "SC", "SCN", "G", "RG", "K"];
const RELATIVE: [&str; 5] = ["Td", "TD", "T*", "'", "\""];
const COLOR_OPS: [&str; 12] = ["cs", "sc", "scn", "g", "rg", "k", "CS", "SC", "SCN", "G", "RG", "K"];
const PATH: [&str; 7] = ["m", "l", "c", "v", "y", "h", "re"];
const PAINT: [&str; 10] = ["S", "s", "f", "F", "f*", "B", "B*", "b", "b*", "n"];

#[derive(Debug, Clone)]
pub struct State {
    ctm: Matrix,
    font: Option<Object>,
    size: f64,
    tc: f64,
    tw: f64,
    tz: f64,
    tl: f64,
    ts: f64,
    tr: i64,
    fill: Vec<Operation>,
    stroke: Vec<Operation>,
    lw: Option<f64>,
    gs: Vec<Object>,
    clips: Vec<(Matrix, Vec<Operation>, String)>,
    tm: [f64; 4],
    oc: Vec<Operation>,
    tm_full: Option<Matrix>,
    block: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            ctm: IDENTITY,
            font: None,
            size: 0.0,
            tc: 0.0,
            tw: 0.0,
            tz: 100.0,
            tl: 0.0,
            ts: 0.0,
            tr: 0,
            fill: vec![],
            stroke: vec![],
            lw: None,
            gs: vec![],
            clips: vec![],
            tm: [1.0, 0.0, 0.0, 1.0],
            oc: vec![],
            tm_full: None,
            block: 0,
        }
    }
}

fn nums(o: &[Object]) -> Vec<f64> {
    o.iter().filter_map(pdf::num).collect()
}

fn m6(v: &[f64]) -> Matrix {
    [v[0], v[1], v[2], v[3], v[4], v[5]]
}

/// Graphics/text state at every show-text operator, by operator index.
pub fn states(ops: &[Operation]) -> std::collections::HashMap<usize, State> {
    let mut st = State::default();
    let mut tlm = IDENTITY;
    let mut exact = true;
    let mut block = 0;
    let mut stack: Vec<State> = Vec::new();
    let mut marked: Vec<Operation> = Vec::new();
    let mut path: Vec<Operation> = Vec::new();
    let mut pending: Option<String> = None;
    let mut out = std::collections::HashMap::new();
    for (n, op) in ops.iter().enumerate() {
        let o = &op.operands;
        let v = nums(o);
        match op.operator.as_str() {
            "q" => stack.push(st.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    st = s;
                }
            }
            "cm" if v.len() == 6 => st.ctm = mul(&m6(&v), &st.ctm),
            "w" if !v.is_empty() => st.lw = Some(v[0]),
            "gs" if !o.is_empty() => st.gs.push(o[0].clone()),
            "cs" => st.fill = vec![op.clone()],
            "sc" | "scn" => {
                let mut f: Vec<Operation> = st.fill.iter().filter(|x| x.operator == "cs").take(1).cloned().collect();
                f.push(op.clone());
                st.fill = f;
            }
            "g" | "rg" | "k" => st.fill = vec![op.clone()],
            "CS" => st.stroke = vec![op.clone()],
            "SC" | "SCN" => {
                let mut f: Vec<Operation> = st.stroke.iter().filter(|x| x.operator == "CS").take(1).cloned().collect();
                f.push(op.clone());
                st.stroke = f;
            }
            "G" | "RG" | "K" => st.stroke = vec![op.clone()],
            p if PATH.contains(&p) => path.push(op.clone()),
            "W" | "W*" => pending = Some(op.operator.clone()),
            p if PAINT.contains(&p) => {
                if let Some(w) = pending.take() {
                    st.clips.push((st.ctm, std::mem::take(&mut path), w));
                }
                path.clear();
            }
            "BT" => {
                st.tm = [1.0, 0.0, 0.0, 1.0];
                tlm = IDENTITY;
                exact = true;
                block += 1;
            }
            "Tm" if v.len() == 6 => {
                st.tm = [v[0], v[1], v[2], v[3]];
                tlm = m6(&v);
                exact = true;
            }
            "Td" | "TD" if v.len() == 2 => {
                tlm = mul(&[1.0, 0.0, 0.0, 1.0, v[0], v[1]], &tlm);
                exact = true;
                if op.operator == "TD" {
                    st.tl = -v[1];
                }
            }
            "T*" => {
                tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -st.tl], &tlm);
                exact = true;
            }
            "Tf" if o.len() == 2 => {
                st.font = Some(o[0].clone());
                st.size = pdf::num(&o[1]).unwrap_or(0.0);
            }
            "Tc" if !v.is_empty() => st.tc = v[0],
            "Tw" if !v.is_empty() => st.tw = v[0],
            "Tz" if !v.is_empty() => st.tz = v[0],
            "TL" if !v.is_empty() => st.tl = v[0],
            "Ts" if !v.is_empty() => st.ts = v[0],
            "Tr" if !v.is_empty() => st.tr = v[0] as i64,
            "BDC" | "BMC" => marked.push(op.clone()),
            "EMC" => {
                marked.pop();
            }
            _ => {}
        }
        if SHOW.contains(&op.operator.as_str()) {
            if op.operator == "'" || op.operator == "\"" {
                tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -st.tl], &tlm);
                exact = true;
            }
            if op.operator == "\"" && v.len() >= 2 {
                st.tw = v[0];
                st.tc = v[1];
            }
            let mut snap = st.clone();
            snap.oc = marked.iter().filter(|m| m.operator == "BDC" && matches!(m.operands.first(), Some(Object::Name(n)) if n == b"OC")).cloned().collect();
            snap.tm_full = exact.then_some(tlm);
            snap.block = block;
            out.insert(n, snap);
            exact = false;
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Group {
    ops: Vec<Operation>,
    state: State,
    start: Matrix,
}

#[derive(Debug, Clone)]
pub struct Replay {
    pub label: String,
    pub page: usize,
    pub form: Option<ObjectId>,
    pub groups: Vec<Group>,
    /// target space
    pub bbox: [f64; 4],
    /// first glyph, target space
    pub origin: (f64, f64),
}

/// What it takes to redraw line `line_id` (reading `old`), or why it can't be moved.
pub fn capture(doc: &Document, line_id: &str, old: &str) -> Result<Result<Replay, String>, EditError> {
    let label = line_id.rsplitn(3, '|').nth(2).ok_or(EditError::Stale(line_id.into()))?.to_string();
    let mut parts = line_id.rsplitn(3, '|');
    let (k1, k0) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let t: Target = crate::targets::targets(doc).into_iter().find(|t| t.label == label).ok_or(EditError::Stale(line_id.into()))?;
    let mut cache = FontCache::default();
    let r = crate::lines::read(doc, t, &mut cache).ok_or(EditError::Stale(line_id.into()))?;
    let (f, it) = (&r.flat, &r.it);
    let span = spans(f).into_iter().find(|&(lo, hi)| {
        let gl: Vec<usize> = (lo..hi).filter_map(|i| f.map[i]).collect();
        !gl.is_empty() && glyph_key(&it.glyphs[gl[0]]) == k0 && glyph_key(&it.glyphs[*gl.last().unwrap()]) == k1 && f.text(lo, hi) == old
    });
    let Some((lo, hi)) = span else { return Err(EditError::Stale(line_id.into())) };
    let mut gl: Vec<usize> = Vec::new();
    for i in lo..hi {
        if let Some(g) = f.map[i] {
            if !gl.contains(&g) {
                gl.push(g);
            }
        }
    }
    let mut ops: Vec<usize> = gl.iter().map(|&g| it.glyphs[g].op).collect();
    ops.sort();
    ops.dedup();
    // an instruction may draw more than this line (a table row written as one
    // TJ): the line must be one unbroken stretch of it, and only the line's
    // first and last instructions may be shared
    let mut partial: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for &n in &ops {
        let all: Vec<usize> = (0..it.glyphs.len()).filter(|&i| it.glyphs[i].op == n).collect();
        let mine: Vec<usize> = all.iter().enumerate().filter(|(_, g)| gl.contains(g)).map(|(k, _)| k).collect();
        if mine.len() == all.len() {
            continue;
        }
        let (a, b) = (mine[0], *mine.last().unwrap());
        if b - a + 1 != mine.len() || (a > 0 && n != ops[0]) || (b + 1 < all.len() && n != *ops.last().unwrap()) {
            return Ok(Err(INTERLEAVED.into()));
        }
        partial.insert(n);
    }
    let st = states(&r.ops);
    for &n in &ops {
        let Some(s) = st.get(&n) else { return Ok(Err(UNREAD.into())) };
        if let Some(Object::Name(fname)) = &s.font {
            if it.fonts.get(fname).is_some_and(|f| f.vertical) {
                return Ok(Err(VERTICAL.into()));
            }
        }
    }
    let mut groups_ix: Vec<Vec<usize>> = Vec::new();
    for &n in &ops {
        match groups_ix.last_mut() {
            Some(g) if st[&g[g.len() - 1]].block == st[&n].block => g.push(n),
            _ => groups_ix.push(vec![n]),
        }
    }
    let mut groups = Vec::new();
    for g in groups_ix {
        let (first, last) = (g[0], g[g.len() - 1]);
        let mut between: Vec<Operation> = Vec::new();
        for (k, op) in r.ops.iter().enumerate().take(last + 1).skip(first) {
            let name = op.operator.as_str();
            if SHOW.contains(&name) && !g.contains(&k) {
                return Ok(Err(INTERLEAVED.into()));
            }
            if SHOW.contains(&name) && partial.contains(&k) {
                let Some(font) = st.get(&k).and_then(|s| match &s.font { Some(Object::Name(f)) => it.fonts.get(f).cloned(), _ => None }) else {
                    return Ok(Err(UNREAD.into()));
                };
                let op_glyphs: Vec<usize> = (0..it.glyphs.len()).filter(|&i| it.glyphs[i].op == k).collect();
                between.push(trim_show(op, &font, &op_glyphs, &gl));
            } else if SHOW.contains(&name) || TEXT_OPS.contains(&name) {
                between.push(op.clone());
            }
        }
        let s = st[&first].clone();
        // a shared first instruction is redrawn from where the line's first glyph stands
        let start = match s.tm_full.filter(|_| !partial.contains(&first)) {
            Some(m) => m,
            None => {
                // Tm advanced by earlier text in the block: start where the first glyph was drawn
                if between.iter().any(|o| RELATIVE.contains(&o.operator.as_str())) {
                    return Ok(Err(UNREAD.into()));
                }
                let g0 = gl.iter().map(|&i| &it.glyphs[i]).filter(|g| g.op == first).min_by_key(|g| (g.frag, g.byte)).unwrap();
                let inv = invert(&s.ctm).unwrap_or(IDENTITY);
                let (px, py) = apply(&inv, g0.x, g0.y);
                let [a, b, c, d] = s.tm;
                if between[0].operator == "TJ" {
                    if let Some(Object::Array(arr)) = between[0].operands.first() {
                        let trimmed: Vec<Object> = arr.iter().skip_while(|o| !matches!(o, Object::String(..))).cloned().collect();
                        between[0] = Operation::new("TJ", vec![Object::Array(trimmed)]);
                    }
                }
                [a, b, c, d, px - s.ts * c, py - s.ts * d]
            }
        };
        if matches!(between[0].operator.as_str(), "'" | "\"") {
            // the text is the last operand ("\"" has two spacings before it)
            let Some(text) = between[0].operands.last().cloned() else { return Ok(Err(UNREAD.into())) };
            between[0] = Operation::new("Tj", vec![text]);
        }
        groups.push(Group { ops: between, state: s, start });
    }
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for &i in &gl {
        let g = &it.glyphs[i];
        let (ex, ey) = g.end();
        b = [b[0].min(g.x.min(ex)), b[1].min(g.y.min(ey) - 0.3 * g.size), b[2].max(g.x.max(ex)), b[3].max(g.y.max(ey) + 0.9 * g.size)];
    }
    let g0 = &it.glyphs[gl[0]];
    let form = match r.target.source {
        Source::Stream(id) => Some(id),
        Source::Page(_) => None,
    };
    Ok(Ok(Replay { label, page: r.target.page, form, groups, bbox: b, origin: (g0.x, g0.y) }))
}

/// `op` drawing only the glyphs in `keep` (one unbroken stretch of it), with the
/// spacing written between them.
fn trim_show(op: &Operation, font: &crate::font::Font, op_glyphs: &[usize], keep: &[usize]) -> Operation {
    let elements: Vec<Object> = match (op.operator.as_str(), op.operands.last()) {
        ("TJ", Some(Object::Array(a))) => a.clone(),
        (_, Some(o @ Object::String(..))) => vec![o.clone()],
        _ => return op.clone(),
    };
    let total = op_glyphs.iter().filter(|g| keep.contains(g)).count();
    let (mut done, mut gi) = (0, 0);
    let mut out = Vec::new();
    for el in elements {
        match el {
            Object::String(bytes, fmt) => {
                let mut cur = Vec::new();
                for c in font.codes(&bytes) {
                    if op_glyphs.get(gi).is_some_and(|g| keep.contains(g)) {
                        cur.extend_from_slice(&bytes[c.pos..c.pos + c.len]);
                        done += 1;
                    }
                    gi += 1;
                }
                if !cur.is_empty() {
                    out.push(Object::String(cur, fmt));
                }
            }
            o => {
                if done > 0 && done < total {
                    out.push(o);
                }
            }
        }
    }
    Operation::new("TJ", vec![Object::Array(out)])
}

fn real(v: f64) -> Object {
    Object::Real((v * 1e6).round() / 1e6)
}

fn mat(m: &Matrix) -> Vec<Object> {
    m.iter().map(|v| real(*v)).collect()
}

/// Instructions that redraw the line transformed by `g` (target space),
/// optionally in `color` (RGB). `bbox`: a form's /BBox, which clipped the line
/// where it was; it moves with the line.
pub fn emit(rep: &Replay, g: &Matrix, color: Option<[f64; 3]>, bbox: Option<[f64; 4]>) -> Vec<Operation> {
    let mut out = vec![Operation::new("q", vec![])];
    if let Some([x0, y0, x1, y1]) = bbox {
        let pts: Vec<(f64, f64)> = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].iter().map(|&(x, y)| apply(g, x, y)).collect();
        out.push(Operation::new("m", vec![real(pts[0].0), real(pts[0].1)]));
        for p in &pts[1..] {
            out.push(Operation::new("l", vec![real(p.0), real(p.1)]));
        }
        out.extend([Operation::new("h", vec![]), Operation::new("W", vec![]), Operation::new("n", vec![])]);
    }
    let mut clips_done = false;
    for cap in &rep.groups {
        let st = &cap.state;
        if !clips_done {
            // each clip moves with the line, so it cuts the line exactly as before
            for (ctm, path, w) in &st.clips {
                let cg = mul(ctm, g);
                out.push(Operation::new("cm", mat(&cg)));
                out.extend(path.iter().cloned());
                out.push(Operation::new(w, vec![]));
                out.push(Operation::new("n", vec![]));
                out.push(Operation::new("cm", mat(&invert(&cg).unwrap_or(IDENTITY))));
            }
            clips_done = true;
        }
        let m = mul(&st.ctm, g);
        out.push(Operation::new("q", vec![]));
        out.push(Operation::new("cm", mat(&m)));
        for name in &st.gs {
            out.push(Operation::new("gs", vec![name.clone()]));
        }
        out.push(Operation::new("w", vec![real(st.lw.unwrap_or(1.0))]));
        match color {
            Some(c) => {
                out.push(Operation::new("rg", c.iter().map(|v| real(*v)).collect()));
                out.push(Operation::new("RG", c.iter().map(|v| real(*v)).collect()));
            }
            None => {
                // the colour in effect, or the default (black): never what the page left behind
                if st.fill.is_empty() {
                    out.push(Operation::new("g", vec![Object::Integer(0)]));
                } else {
                    out.extend(st.fill.iter().cloned());
                }
                if st.stroke.is_empty() {
                    out.push(Operation::new("G", vec![Object::Integer(0)]));
                } else {
                    out.extend(st.stroke.iter().cloned());
                }
            }
        }
        out.extend(st.oc.iter().cloned());
        out.push(Operation::new("BT", vec![]));
        if let Some(f) = &st.font {
            out.push(Operation::new("Tf", vec![f.clone(), real(st.size)]));
        }
        out.push(Operation::new("Tc", vec![real(st.tc)]));
        out.push(Operation::new("Tw", vec![real(st.tw)]));
        out.push(Operation::new("Tz", vec![real(st.tz)]));
        out.push(Operation::new("TL", vec![real(st.tl)]));
        out.push(Operation::new("Ts", vec![real(st.ts)]));
        out.push(Operation::new("Tr", vec![Object::Integer(st.tr)]));
        out.push(Operation::new("Tm", mat(&cap.start)));
        for op in &cap.ops {
            if color.is_some() && COLOR_OPS.contains(&op.operator.as_str()) {
                continue;
            }
            out.push(op.clone());
        }
        out.push(Operation::new("ET", vec![]));
        for _ in &st.oc {
            out.push(Operation::new("EMC", vec![]));
        }
        out.push(Operation::new("Q", vec![]));
    }
    out.push(Operation::new("Q", vec![]));
    out
}

/// Append `ops` to the content of target `label`, isolated from the state the
/// existing content leaves behind. `grow` (target space): where the drawing
/// goes, so a form's /BBox can make room (its old content stays clipped to the old box).
pub fn append_to_target(doc: &mut Document, label: &str, ops: Vec<Operation>, grow: Option<[f64; 4]>) -> Result<(), String> {
    let t = crate::targets::targets(doc).into_iter().find(|t| t.label == label).ok_or("the element to edit is gone")?;
    let data = Content { operations: ops }.encode().map_err(|e| e.to_string())?;
    let existing = t.operations(doc)?;
    let (before, after) = crate::addtext::isolation_of(&existing)?;
    match t.source {
        Source::Page(pid) => crate::addtext::add_streams_pub(doc, pid, before, [after, data, b"\n".to_vec()].concat()),
        Source::Stream(id) => {
            let Ok(Object::Stream(s)) = doc.get_object(id) else { return Err("the element to edit is gone".into()) };
            let mut old = crate::pdf::decoded(s);
            let bbox = pdf::get_array(doc, &s.dict, b"BBox").map(|a| pdf::nums(doc, a)).filter(|v| v.len() == 4);
            let (mut before, mut after) = (before, after);
            let mut new_bbox = None;
            if let (Some(b), Some(g)) = (bbox, grow) {
                let inside = g[0] >= b[0] && g[1] >= b[1] && g[2] <= b[2] && g[3] <= b[3];
                if b[2] > b[0] && b[3] > b[1] && !inside {
                    let clip = format!("q {} {} {} {} re W n\n", b[0], b[1], b[2] - b[0], b[3] - b[1]).into_bytes();
                    old = [clip, before.clone(), old, b"\n".to_vec(), after.clone(), b"Q\n".to_vec()].concat();
                    before = Vec::new();
                    after = Vec::new();
                    new_bbox = Some([b[0].min(g[0]), b[1].min(g[1]), b[2].max(g[2]), b[3].max(g[3])]);
                }
            }
            let content = [before, old, b"\n".to_vec(), after, data, b"\n".to_vec()].concat();
            let Ok(Object::Stream(s)) = doc.get_object_mut(id) else { return Err("the element to edit is gone".into()) };
            if let Some(nb) = new_bbox {
                s.dict.set("BBox", Object::Array(nb.iter().map(|v| Object::Real(*v)).collect()));
            }
            s.dict.remove(b"DecodeParms");
            s.set_plain_content(content);
            let _ = s.compress();
            Ok(())
        }
    }
}

/// A move, resize or recolour of an existing line (view space).
#[derive(Debug, Clone)]
pub struct Move {
    pub line_id: String,
    pub old: String,
    pub page: usize,
    /// new baseline start, view space
    pub x: f64,
    pub y: f64,
    pub size: Option<f64>,
    pub color: Option<[f64; 3]>,
}

/// Where a moved line appears afterwards: (page, view-space rect).
pub struct Planned {
    pub mv: Move,
    pub line: Line,
    pub rep: Replay,
    pub g: Matrix,
    pub boxes: Vec<(usize, [f64; 4])>,
    pub grow: [f64; 4],
}

fn rect_through(r: &[f64; 4], m: &Matrix) -> [f64; 4] {
    let pts: Vec<(f64, f64)> = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].iter().map(|&(x, y)| apply(m, x, y)).collect();
    let xs = pts.iter().map(|p| p.0);
    let ys = pts.iter().map(|p| p.1);
    [xs.clone().fold(f64::MAX, f64::min), ys.clone().fold(f64::MAX, f64::min), xs.fold(f64::MIN, f64::max), ys.fold(f64::MIN, f64::max)]
        .map(|v| (v * 1000.0).round() / 1000.0)
}

/// Work out each move against `doc` (before anything changes).
pub fn plan(doc: &Document, moves: &[Move], lines: &std::collections::HashMap<String, Line>) -> Result<Vec<Result<Planned, String>>, EditError> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let placements = crate::lines::form_placements(doc, 0);
    let mut out = Vec::new();
    for m in moves {
        let ln = lines.get(&m.line_id).ok_or(EditError::Stale(m.line_id.clone()))?.clone();
        let rep = match capture(doc, &m.line_id, &m.old)? {
            Ok(r) => r,
            Err(e) => {
                out.push(Err(e));
                continue;
            }
        };
        let Some(&pid) = pages.get(m.page) else {
            out.push(Err("no such page".into()));
            continue;
        };
        let p_mat = match rep.form {
            Some(f) => match placements.get(&f).and_then(|v| v.iter().find(|(p, _)| *p == m.page)) {
                Some((_, pm)) => *pm,
                None => {
                    out.push(Err("this text isn't drawn on that page".into()));
                    continue;
                }
            },
            None if rep.page != m.page => {
                out.push(Err("this text isn't drawn on that page".into()));
                continue;
            }
            None => IDENTITY,
        };
        let (vm, _, _) = view_matrix(doc, pid);
        let to_user = invert(&vm).unwrap_or(IDENTITY);
        let o = apply(&p_mat, rep.origin.0, rep.origin.1);
        // the move as asked, applied to the exact origin; measured on the page it was
        // asked on (a shared form's line is listed with its place on the first page)
        let here = if rep.form.is_some() { apply(&vm, o.0, o.1) } else { (ln.origin[0], ln.origin[1]) };
        let (dx, dy) = (m.x - here.0, m.y - here.1);
        let dv = (dx * to_user[0] + dy * to_user[2], dx * to_user[1] + dy * to_user[3]);
        let n = (o.0 + dv.0, o.1 + dv.1);
        let s = match m.size {
            Some(sz) if ln.size > 0.0 && sz > 0.0 => sz / ln.size,
            _ => 1.0,
        };
        let g_user = mul(&mul(&[1.0, 0.0, 0.0, 1.0, -o.0, -o.1], &[s, 0.0, 0.0, s, 0.0, 0.0]), &[1.0, 0.0, 0.0, 1.0, n.0, n.1]);
        let p_inv = invert(&p_mat).unwrap_or(IDENTITY);
        let g_target = mul(&mul(&p_mat, &g_user), &p_inv);
        // where the line will be, page by page
        let where_: Vec<(usize, Matrix)> = match rep.form {
            None => vec![(rep.page, IDENTITY)],
            Some(f) => placements.get(&f).cloned().unwrap_or_default(),
        };
        let mut boxes = Vec::new();
        let mut seen: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for (p, pp) in where_ {
            let k = *seen.get(&p).unwrap_or(&0);
            seen.insert(p, k + 1);
            let Some(old) = ln.placements.get(&p).and_then(|v| v.get(k)) else { continue };
            let (pvm, _, _) = view_matrix(doc, pages[p]);
            let pinv = invert(&pvm).unwrap_or(IDENTITY);
            let h = mul(&mul(&invert(&pp).unwrap_or(IDENTITY), &g_target), &pp);
            boxes.push((p, rect_through(old, &mul(&mul(&pinv, &h), &pvm))));
        }
        let gb = rect_through(&rep.bbox, &g_target);
        let pad = gb[3] - gb[1];
        let grow = [gb[0] - pad, gb[1] - pad, gb[2] + pad, gb[3] + pad];
        out.push(Ok(Planned { mv: m.clone(), line: ln, rep, g: g_target, boxes, grow }));
    }
    Ok(out)
}

/// Replay the planned moves on `doc` (after the lines were deleted).
pub fn replay(doc: &mut Document, planned: &[Planned]) -> Result<(), String> {
    for p in planned {
        let bbox = p.rep.form.and_then(|id| match doc.get_object(id) {
            Ok(Object::Stream(s)) => pdf::get_array(doc, &s.dict, b"BBox").map(|a| pdf::nums(doc, a)).filter(|v| v.len() == 4).map(|v| [v[0], v[1], v[2], v[3]]),
            _ => None,
        });
        let ops = emit(&p.rep, &p.g, p.mv.color, bbox);
        append_to_target(doc, &p.rep.label, ops, Some(p.grow))?;
    }
    Ok(())
}

impl State {
    pub fn num(&self, k: &str) -> f64 {
        match k {
            "size" => self.size,
            "tc" => self.tc,
            "tw" => self.tw,
            "tz" => self.tz,
            "tl" => self.tl,
            "ts" => self.ts,
            _ => 0.0,
        }
    }
    pub fn tr_value(&self) -> i64 {
        self.tr
    }
    pub fn fill_ops(&self) -> &[Operation] {
        &self.fill
    }
    pub fn stroke_ops(&self) -> &[Operation] {
        &self.stroke
    }
    pub fn tm_value(&self) -> [f64; 4] {
        self.tm
    }
    pub fn ctm_value(&self) -> Matrix {
        self.ctm
    }
    pub fn gs_value(&self) -> &[Object] {
        &self.gs
    }
    pub fn clips_value(&self) -> &[(Matrix, Vec<Operation>, String)] {
        &self.clips
    }
    pub fn oc_value(&self) -> &[Operation] {
        &self.oc
    }
    pub fn font_value(&self) -> Option<&Object> {
        self.font.as_ref()
    }
}
