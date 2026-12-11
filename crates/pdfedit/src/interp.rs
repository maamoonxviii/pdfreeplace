//! Walks a content stream and records every glyph: what it reads, where it
//! is, how wide it is, and exactly which bytes of which operator drew it.
use std::collections::HashMap;
use std::rc::Rc;

use lopdf::content::Operation;
use lopdf::{Dictionary, Document, Object};

use crate::font::{Code, Font};
use crate::pdf;

pub type Matrix = [f64; 6];
pub const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// a × b (PDF row-vector convention: apply a, then b)
pub fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

pub fn apply(m: &Matrix, x: f64, y: f64) -> (f64, f64) {
    (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
}

pub fn invert(m: &Matrix) -> Option<Matrix> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return None;
    }
    let (a, b, c, d) = (m[3] / det, -m[1] / det, -m[2] / det, m[0] / det);
    Some([a, b, c, d, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * d)])
}

#[derive(Debug, Clone)]
pub struct TextState {
    pub font: Option<Vec<u8>>,
    pub size: f64,
    pub tc: f64,
    pub tw: f64,
    pub th: f64,
    pub tl: f64,
    pub rise: f64,
    pub render: u8,
}

impl Default for TextState {
    fn default() -> Self {
        Self { font: None, size: 0.0, tc: 0.0, tw: 0.0, th: 1.0, tl: 0.0, rise: 0.0, render: 0 }
    }
}

#[derive(Debug, Clone)]
pub struct Glyph {
    /// operator index in the target's content
    pub op: usize,
    /// byte offset of this code inside its string
    pub byte: usize,
    /// for TJ: index of the array element (the string) holding it
    pub frag: Option<usize>,
    pub code: Code,
    pub text: String,
    /// font resource name (key in /Font)
    pub font: Vec<u8>,
    /// origin in target space
    pub x: f64,
    pub y: f64,
    /// advance in target space (distance along the baseline)
    pub width: f64,
    /// em size in target space
    pub size: f64,
    /// text rendering matrix (glyph space × 1/size … → target space)
    pub trm: Matrix,
    pub ts: TextState,
    /// advance in unscaled text space (what Tm moves by)
    pub adv: f64,
    pub fill: Vec<f64>,
}

impl Glyph {
    /// Baseline direction (unit vector) in target space.
    pub fn dir(&self) -> (f64, f64) {
        let (dx, dy) = (self.trm[0], self.trm[1]);
        let n = (dx * dx + dy * dy).sqrt().max(1e-9);
        (dx / n, dy / n)
    }

    pub fn end(&self) -> (f64, f64) {
        let (ux, uy) = self.dir();
        (self.x + ux * self.width, self.y + uy * self.width)
    }
}

/// The text drawn by one show-text operator.
#[derive(Debug, Clone)]
pub struct Run {
    pub op: usize,
    /// glyph index range
    pub start: usize,
    pub end: usize,
    /// text matrix and CTM when the operator began
    pub tm: Matrix,
    pub ctm: Matrix,
}

pub struct Interpreted {
    pub glyphs: Vec<Glyph>,
    pub runs: Vec<Run>,
    pub fonts: HashMap<Vec<u8>, Rc<Font>>,
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    ts: TextState,
    fill: Vec<f64>,
}

/// Font cache shared across targets of one document (by object id).
#[derive(Default)]
pub struct FontCache {
    by_id: HashMap<lopdf::ObjectId, Rc<Font>>,
}

impl FontCache {
    pub fn get(&mut self, doc: &Document, obj: &Object) -> Option<Rc<Font>> {
        if let Some(id) = pdf::ref_id(obj) {
            if let Some(f) = self.by_id.get(&id) {
                return Some(f.clone());
            }
            let f = Rc::new(Font::load(doc, obj)?);
            self.by_id.insert(id, f.clone());
            return Some(f);
        }
        Font::load(doc, obj).map(Rc::new)
    }

    pub fn forget(&mut self, id: lopdf::ObjectId) {
        self.by_id.remove(&id);
    }
}

fn nums(ops: &[Object]) -> Vec<f64> {
    ops.iter().filter_map(pdf::num).collect()
}

pub fn interpret(doc: &Document, ops: &[Operation], resources: Option<&Dictionary>, cache: &mut FontCache, ctm0: Matrix) -> Interpreted {
    let font_dict = resources.and_then(|r| pdf::get_dict(doc, r, b"Font"));
    let mut fonts: HashMap<Vec<u8>, Rc<Font>> = HashMap::new();
    let mut font_of = |name: &[u8]| -> Option<Rc<Font>> {
        if let Some(f) = fonts.get(name) {
            return Some(f.clone());
        }
        let obj = font_dict?.get(name).ok()?;
        let f = cache.get(doc, obj)?;
        fonts.insert(name.to_vec(), f.clone());
        Some(f)
    };
    let mut glyphs = Vec::new();
    let mut runs = Vec::new();
    let mut gs = GState { ctm: ctm0, ts: TextState::default(), fill: vec![0.0] };
    let mut stack: Vec<GState> = Vec::new();
    let mut tm = IDENTITY;
    let mut tlm = IDENTITY;

    for (i, op) in ops.iter().enumerate() {
        let a = &op.operands;
        match op.operator.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" => {
                let v = nums(a);
                if v.len() == 6 {
                    gs.ctm = mul(&[v[0], v[1], v[2], v[3], v[4], v[5]], &gs.ctm);
                }
            }
            "g" | "rg" | "k" | "sc" | "scn" => {
                let v = nums(a);
                if !v.is_empty() {
                    gs.fill = v;
                }
            }
            "BT" => {
                tm = IDENTITY;
                tlm = IDENTITY;
            }
            "Tf" => {
                if let (Some(Object::Name(n)), Some(s)) = (a.first(), a.get(1).and_then(pdf::num)) {
                    gs.ts.font = Some(n.clone());
                    gs.ts.size = s;
                }
            }
            "Tc" => gs.ts.tc = a.first().and_then(pdf::num).unwrap_or(0.0),
            "Tw" => gs.ts.tw = a.first().and_then(pdf::num).unwrap_or(0.0),
            "Tz" => gs.ts.th = a.first().and_then(pdf::num).unwrap_or(100.0) / 100.0,
            "TL" => gs.ts.tl = a.first().and_then(pdf::num).unwrap_or(0.0),
            "Ts" => gs.ts.rise = a.first().and_then(pdf::num).unwrap_or(0.0),
            "Tr" => gs.ts.render = a.first().and_then(pdf::num).unwrap_or(0.0) as u8,
            "Td" | "TD" => {
                let v = nums(a);
                if v.len() == 2 {
                    if op.operator == "TD" {
                        gs.ts.tl = -v[1];
                    }
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, v[0], v[1]], &tlm);
                    tm = tlm;
                }
            }
            "Tm" => {
                let v = nums(a);
                if v.len() == 6 {
                    tlm = [v[0], v[1], v[2], v[3], v[4], v[5]];
                    tm = tlm;
                }
            }
            "T*" => {
                tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -gs.ts.tl], &tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" | "TJ" => {
                if op.operator == "'" || op.operator == "\"" {
                    if op.operator == "\"" {
                        let v = nums(a);
                        if v.len() >= 2 {
                            gs.ts.tw = v[0];
                            gs.ts.tc = v[1];
                        }
                    }
                    tlm = mul(&[1.0, 0.0, 0.0, 1.0, 0.0, -gs.ts.tl], &tlm);
                    tm = tlm;
                }
                let Some(fname) = gs.ts.font.clone() else { continue };
                let Some(font) = font_of(&fname) else { continue };
                let start = glyphs.len();
                let run_tm = tm;
                let mut show = |bytes: &[u8], frag: Option<usize>, tm: &mut Matrix| {
                    for c in font.codes(bytes) {
                        let ts = &gs.ts;
                        let w0 = font.width(&c) / 1000.0;
                        let space = c.len == 1 && c.code == 32;
                        let adv = (w0 * ts.size + ts.tc + if space { ts.tw } else { 0.0 }) * ts.th;
                        let trm = mul(&mul(&[ts.size * ts.th, 0.0, 0.0, ts.size, 0.0, ts.rise], tm), &gs.ctm);
                        let full = mul(tm, &gs.ctm);
                        let (vx, vy) = (adv * full[0], adv * full[1]);
                        let size = (trm[2] * trm[2] + trm[3] * trm[3]).sqrt();
                        let text = font.text(c.code);
                        glyphs.push(Glyph {
                            op: i,
                            byte: c.pos,
                            frag,
                            text,
                            font: fname.clone(),
                            x: trm[4],
                            y: trm[5],
                            width: (vx * vx + vy * vy).sqrt(),
                            size,
                            trm,
                            ts: ts.clone(),
                            adv,
                            fill: gs.fill.clone(),
                            code: c,
                        });
                        *tm = mul(&[1.0, 0.0, 0.0, 1.0, adv, 0.0], tm);
                    }
                };
                match (op.operator.as_str(), a.last()) {
                    ("TJ", Some(Object::Array(items))) => {
                        // fragment = which string of the array (numbers aren't counted)
                        let mut nth = 0;
                        for it in items.iter() {
                            match it {
                                Object::String(s, _) => {
                                    show(s, Some(nth), &mut tm);
                                    nth += 1;
                                }
                                o => {
                                    if let Some(n) = pdf::num(o) {
                                        let tx = -n / 1000.0 * gs.ts.size * gs.ts.th;
                                        tm = mul(&[1.0, 0.0, 0.0, 1.0, tx, 0.0], &tm);
                                    }
                                }
                            }
                        }
                    }
                    (_, Some(Object::String(s, _))) => show(s, None, &mut tm),
                    _ => {}
                }
                if glyphs.len() > start {
                    runs.push(Run { op: i, start, end: glyphs.len(), tm: run_tm, ctm: gs.ctm });
                }
            }
            _ => {}
        }
    }
    Interpreted { glyphs, runs, fonts }
}
