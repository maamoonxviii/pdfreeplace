//! Changing text in place: the matched glyphs' bytes are rewritten in their own
//! font; nothing else in the operator moves unless the chosen fit says so.
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use lopdf::content::Operation;
use lopdf::{Document, Object, StringFormat};

use crate::font::Font;
use crate::interp::{FontCache, Glyph, IDENTITY, Interpreted, interpret};
use crate::locate::{self, Flat, Located};
use crate::pdf;
use crate::rules::{self, Rule};
use crate::targets::{self, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// new text at its natural width, the rest of its run follows (default)
    Flow,
    /// new text at its natural width, everything after it stays exactly in place
    Keep,
    /// new text scaled horizontally to the old width
    Squeeze,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub fit: Fit,
    /// edge of the old span the new text keeps: 0 left, 0.5 centre, 1 right
    pub align: f64,
    pub metadata: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { fit: Fit::Flow, align: 0.0, metadata: true }
    }
}

#[derive(Debug, Clone)]
pub struct Edit {
    pub target: String,
    pub page: usize,
    pub rule: usize,
    pub old: String,
    pub new: String,
    pub success: bool,
    /// "kept", "extended" or "failed"
    pub font_action: String,
    pub warnings: Vec<String>,
    /// in the target's own space
    pub bbox: [f64; 4],
    pub width_change: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub edits: Vec<Edit>,
    /// (where, old, new) for metadata, form field values and comments
    pub metadata: Vec<(String, String, String)>,
    /// why the search itself could not be completed (the result is then not to be used)
    pub errors: Vec<String>,
}

/// Something that can supply the full font a subset was made from.
pub trait FontSource {
    /// Font file bytes for this PostScript (or full) name, only if it is that exact font.
    fn find(&self, name: &str) -> Option<Vec<u8>>;
}

pub struct NoFonts;
impl FontSource for NoFonts {
    fn find(&self, _: &str) -> Option<Vec<u8>> {
        None
    }
}

/// One piece of work inside one operator.
#[derive(Debug, Clone)]
struct OpEdit {
    item: usize,
    /// glyph indices (of this operator) being replaced, in order
    glyphs: Vec<usize>,
    /// bytes drawn in their place (None: only removed, following text held in place)
    bytes: Option<Vec<u8>>,
}

fn bbox(glyphs: &[&Glyph]) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for g in glyphs {
        let (ex, ey) = g.end();
        b[0] = b[0].min(g.x.min(ex));
        b[1] = b[1].min(g.y.min(ey) - 0.25 * g.size);
        b[2] = b[2].max(g.x.max(ex));
        b[3] = b[3].max(g.y.max(ey) + 0.75 * g.size);
    }
    b
}

struct Planned {
    edits: Vec<Edit>,
    ops: BTreeMap<usize, Vec<OpEdit>>,
    /// letters a font lacks: font resource name → letters
    missing: BTreeMap<Vec<u8>, Vec<char>>,
    /// which font each failed edit was missing letters in
    missing_in: HashMap<usize, Vec<u8>>,
}

/// Decide, per match, which glyphs go and what is drawn instead.
fn plan(it: &Interpreted, f: &Flat, items: &[Located], target: &Target, fonts: &HashMap<Vec<u8>, Rc<Font>>) -> Planned {
    let mut edits = Vec::new();
    let mut ops: BTreeMap<usize, Vec<OpEdit>> = BTreeMap::new();
    let mut missing_all: BTreeMap<Vec<u8>, Vec<char>> = BTreeMap::new();
    let mut missing_in: HashMap<usize, Vec<u8>> = HashMap::new();
    for (k, item) in items.iter().enumerate() {
        // whole glyphs: a match ending inside a ligature takes the rest of it along
        let mut gl: Vec<usize> = Vec::new();
        for i in item.start..item.end {
            if let Some(g) = f.map[i] {
                if gl.last() != Some(&g) {
                    gl.push(g);
                }
            }
        }
        let mut s = item.start;
        while s > 0 && f.map[s - 1].is_some() && f.map[s - 1] == f.map[item.start] {
            s -= 1;
        }
        let mut e = item.end;
        while e < f.chars.len() && f.map[e].is_some() && f.map[e] == f.map[item.end - 1] {
            e += 1;
        }
        let new = format!("{}{}{}", f.text(s, item.start), item.new, f.text(item.end, e));
        let old = f.text(s, e);
        let glyphs: Vec<&Glyph> = gl.iter().map(|&g| &it.glyphs[g]).collect();
        let mut edit = Edit {
            target: target.label.clone(),
            page: target.page,
            rule: item.rule,
            old: f.text(item.start, item.end),
            new: item.new.clone(),
            success: true,
            font_action: "kept".into(),
            warnings: Vec::new(),
            bbox: bbox(&glyphs),
            width_change: 0.0,
        };
        // per operator, in order of first appearance
        let mut by_op: Vec<(usize, Vec<usize>)> = Vec::new();
        for &g in &gl {
            let op = it.glyphs[g].op;
            match by_op.iter_mut().find(|(o, _)| *o == op) {
                Some((_, v)) => v.push(g),
                None => by_op.push((op, vec![g])),
            }
        }
        let one_char_each = gl.iter().all(|&g| it.glyphs[g].text.chars().count() == 1);
        let seps_kept = (s..e).all(|i| f.map[i].is_some() || {
            let j = i - s;
            new.chars().nth(j) == Some(f.chars[i])
        });
        let mut pieces: Vec<(usize, Vec<usize>, Option<String>)> = Vec::new();
        if by_op.len() > 1 && old.chars().count() == new.chars().count() && one_char_each && seps_kept {
            // same length across operators: each glyph keeps its own operator and place
            let new_chars: Vec<char> = new.chars().collect();
            for (op, gs) in &by_op {
                let mut text = String::new();
                for &g in gs {
                    let pos = (s..e).find(|&i| f.map[i] == Some(g)).unwrap() - s;
                    text.push(new_chars[pos]);
                }
                let was: String = gs.iter().map(|&g| it.glyphs[g].text.as_str()).collect();
                if text != was {
                    pieces.push((*op, gs.clone(), Some(text)));
                }
            }
        } else {
            for (n, (op, gs)) in by_op.iter().enumerate() {
                pieces.push((*op, gs.clone(), if n == 0 { Some(new.clone()) } else { None }));
            }
        }
        let mut planned: Vec<(usize, OpEdit)> = Vec::new();
        for (op, gs, text) in pieces {
            let bytes = match text {
                None => None,
                Some(t) => {
                    let g0 = &it.glyphs[gs[0]];
                    match fonts.get(&g0.font) {
                        Some(font) => match font.encode(&t) {
                            Ok(b) => Some(b),
                            Err(missing) => {
                                edit.success = false;
                                edit.warnings.push(format!(
                                    "the font {} has no {}",
                                    font.ps_name(),
                                    missing.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>().join(", ")
                                ));
                                let m = missing_all.entry(g0.font.clone()).or_default();
                                for c in missing {
                                    if !m.contains(&c) {
                                        m.push(c);
                                    }
                                }
                                missing_in.insert(k, g0.font.clone());
                                break;
                            }
                        },
                        None => {
                            edit.success = false;
                            edit.warnings.push("the font of this text could not be read".into());
                            break;
                        }
                    }
                }
            };
            planned.push((op, OpEdit { item: k, glyphs: gs, bytes }));
        }
        if edit.success {
            for (op, oe) in planned {
                ops.entry(op).or_default().push(oe);
            }
        } else {
            edit.font_action = "failed".into();
        }
        edits.push(edit);
    }
    Planned { edits, ops, missing: missing_all, missing_in }
}

fn tj_number(d: f64, g: &Glyph) -> f64 {
    // a TJ number n moves the pen by -n/1000 * Tfs * Th
    let s = g.ts.size * g.ts.th;
    if s.abs() < 1e-9 { 0.0 } else { (-d * 1000.0 / s * 1000.0).round() / 1000.0 }
}

enum Item {
    Str(Vec<u8>),
    Num(f64),
    /// switch horizontal scaling (squeeze)
    Tz(f64),
}

/// Rebuild one show-text operator with its edits applied.
fn rebuild(op: &Operation, opi: usize, it: &Interpreted, font: &Font, edits: &[OpEdit], opts: &Options, widths: &mut HashMap<usize, f64>) -> Vec<Operation> {
    let glyphs: Vec<usize> = (0..it.glyphs.len()).filter(|&g| it.glyphs[g].op == opi).collect();
    let first_of: HashMap<usize, usize> = edits.iter().enumerate().map(|(k, e)| (e.glyphs[0], k)).collect();
    let in_edit: HashMap<usize, usize> = edits.iter().enumerate().flat_map(|(k, e)| e.glyphs.iter().map(move |&g| (g, k))).collect();
    let last_of: HashMap<usize, usize> = edits.iter().enumerate().map(|(k, e)| (*e.glyphs.last().unwrap(), k)).collect();
    // old widths, internal kerning included
    let elements: Vec<Object> = match (op.operator.as_str(), op.operands.last()) {
        ("TJ", Some(Object::Array(a))) => a.clone(),
        (_, Some(o @ Object::String(..))) => vec![o.clone()],
        _ => return vec![op.clone()],
    };
    let g0 = &it.glyphs[glyphs[0]];
    let mut old_w = vec![0.0f64; edits.len()];
    {
        let mut gi = 0;
        let mut cur: Option<usize> = None;
        for el in &elements {
            match el {
                Object::String(bytes, _) => {
                    for _c in font.codes(bytes) {
                        let g = glyphs[gi];
                        if let Some(&k) = first_of.get(&g) {
                            cur = Some(k);
                        }
                        if let Some(k) = cur {
                            old_w[k] += it.glyphs[g].adv;
                        }
                        if last_of.contains_key(&g) {
                            cur = None;
                        }
                        gi += 1;
                    }
                }
                o => {
                    if let (Some(k), Some(n)) = (cur, pdf::num(o)) {
                        old_w[k] += -n / 1000.0 * g0.ts.size * g0.ts.th;
                    }
                }
            }
        }
    }
    let ts = &g0.ts;
    let new_w = |bytes: &[u8]| -> f64 {
        font.codes(bytes)
            .iter()
            .map(|c| (font.width(c) / 1000.0 * ts.size + ts.tc + if c.len == 1 && c.code == 32 { ts.tw } else { 0.0 }) * ts.th)
            .sum()
    };
    // same number of glyphs: each glyph is swapped where it stands, so spacing
    // written between glyphs (TJ numbers) stays exactly as it was
    let inplace: HashMap<usize, Vec<Vec<u8>>> = edits
        .iter()
        .enumerate()
        .filter_map(|(k, e)| {
            let nb = e.bytes.as_ref()?;
            let codes = font.codes(nb);
            (codes.len() == e.glyphs.len() && opts.fit != Fit::Squeeze)
                .then(|| (k, codes.iter().map(|c| nb[c.pos..c.pos + c.len].to_vec()).collect()))
        })
        .collect();
    let slot: HashMap<usize, (usize, usize)> =
        edits.iter().enumerate().flat_map(|(k, e)| e.glyphs.iter().enumerate().map(move |(i, &g)| (g, (k, i)))).collect();
    let mut items: Vec<Item> = Vec::new();
    let mut cur = Vec::new();
    let flush = |items: &mut Vec<Item>, cur: &mut Vec<u8>| {
        if !cur.is_empty() {
            items.push(Item::Str(std::mem::take(cur)));
        }
    };
    let mut gi = 0;
    let mut inside: Option<usize> = None;
    // "the line follows" ends at a column gap: width an edit gained or lost is
    // given back before the next column, so that column stays where it was
    let mut pending = 0.0f64;
    let column_starts = |g: usize| -> bool {
        let k = glyphs.iter().position(|&x| x == g).unwrap_or(0);
        if k == 0 {
            return false;
        }
        let (p, q) = (&it.glyphs[glyphs[k - 1]], &it.glyphs[g]);
        let up = |x: &crate::interp::Glyph| x.trm[0] > 0.0 && x.trm[1].abs() < 1e-6 && x.trm[2].abs() < 1e-6;
        up(p) && up(q) && q.x - (p.x + p.width) > crate::locate::COLUMN_GAP * p.size.min(q.size).max(1.0)
    };
    for el in &elements {
        match el {
            Object::String(bytes, _) => {
                for c in font.codes(bytes) {
                    let g = glyphs[gi];
                    gi += 1;
                    if inside.is_none() && pending.abs() > 1e-6 && opts.fit == Fit::Flow && column_starts(g) {
                        flush(&mut items, &mut cur);
                        items.push(Item::Num(tj_number(-pending, g0)));
                        pending = 0.0;
                    }
                    if let Some(&(k, i)) = slot.get(&g).filter(|(k, _)| inplace.contains_key(k)) {
                        let parts = &inplace[&k];
                        let e = &edits[k];
                        let old: f64 = e.glyphs.iter().map(|&g| it.glyphs[g].adv).sum();
                        let delta = new_w(&parts.concat()) - old;
                        if i == 0 {
                            widths.insert(e.item, delta);
                            let before = delta * opts.align;
                            if before.abs() > 1e-6 {
                                flush(&mut items, &mut cur);
                                items.push(Item::Num(tj_number(-before, g0)));
                            }
                        }
                        cur.extend_from_slice(&parts[i]);
                        if i + 1 == parts.len() && opts.fit == Fit::Flow {
                            pending += delta - delta * opts.align;
                        }
                        if i + 1 == parts.len() && opts.fit == Fit::Keep {
                            let after = delta - delta * opts.align;
                            if after.abs() > 1e-6 {
                                flush(&mut items, &mut cur);
                                items.push(Item::Num(tj_number(-after, g0)));
                            }
                        }
                        continue;
                    }
                    if let Some(&k) = first_of.get(&g) {
                        flush(&mut items, &mut cur);
                        let e = &edits[k];
                        match &e.bytes {
                            Some(nb) => {
                                let nw = new_w(nb);
                                let delta = nw - old_w[k];
                                widths.insert(e.item, delta);
                                if opts.fit == Fit::Squeeze && nw > 1e-9 && delta.abs() > 1e-6 {
                                    items.push(Item::Tz(ts.th * 100.0 * old_w[k] / nw));
                                    items.push(Item::Str(nb.clone()));
                                    items.push(Item::Tz(ts.th * 100.0));
                                } else {
                                    let before = delta * opts.align;
                                    if before.abs() > 1e-6 {
                                        items.push(Item::Num(tj_number(-before, g0)));
                                    }
                                    items.push(Item::Str(nb.clone()));
                                    let after = delta - before;
                                    if opts.fit == Fit::Flow {
                                        pending += after;
                                    }
                                    if opts.fit == Fit::Keep && after.abs() > 1e-6 {
                                        items.push(Item::Num(tj_number(-after, g0)));
                                    }
                                }
                            }
                            None => items.push(Item::Num(tj_number(old_w[k], g0))),
                        }
                        inside = Some(k);
                    }
                    if inside.is_none() {
                        cur.extend_from_slice(&bytes[c.pos..c.pos + c.len]);
                    }
                    if last_of.contains_key(&g) {
                        inside = None;
                    }
                    let _ = in_edit.get(&g);
                }
            }
            o => {
                if inside.is_none() {
                    if let Some(n) = pdf::num(o) {
                        flush(&mut items, &mut cur);
                        items.push(Item::Num(n));
                    }
                }
            }
        }
    }
    flush(&mut items, &mut cur);
    // emit: one TJ per stretch of the same horizontal scaling
    let mut out = Vec::new();
    match op.operator.as_str() {
        "'" => out.push(Operation::new("T*", vec![])),
        "\"" if op.operands.len() >= 3 => {
            out.push(Operation::new("Tw", vec![op.operands[0].clone()]));
            out.push(Operation::new("Tc", vec![op.operands[1].clone()]));
            out.push(Operation::new("T*", vec![]));
        }
        // written without its two spacings: it only moved to the next line
        "\"" => out.push(Operation::new("T*", vec![])),
        _ => {}
    }
    let mut arr: Vec<Object> = Vec::new();
    let emit = |arr: &mut Vec<Object>, out: &mut Vec<Operation>| {
        if arr.is_empty() {
            return;
        }
        let a = std::mem::take(arr);
        if a.len() == 1 && matches!(a[0], Object::String(..)) {
            out.push(Operation::new("Tj", a));
        } else {
            out.push(Operation::new("TJ", vec![Object::Array(a)]));
        }
    };
    for item in items {
        match item {
            Item::Str(b) => {
                if let Some(Object::String(prev, _)) = arr.last_mut() {
                    prev.extend(b);
                } else {
                    arr.push(Object::String(b, StringFormat::Hexadecimal));
                }
            }
            Item::Num(n) => {
                if n.abs() < 1e-6 {
                    continue;
                }
                if let Some(Object::Real(prev)) = arr.last_mut() {
                    *prev += n;
                } else {
                    arr.push(Object::Real(n));
                }
            }
            Item::Tz(z) => {
                emit(&mut arr, &mut out);
                out.push(Operation::new("Tz", vec![Object::Real(z)]));
            }
        }
    }
    emit(&mut arr, &mut out);
    if out.iter().all(|o| !matches!(o.operator.as_str(), "Tj" | "TJ")) {
        // everything deleted: keep the pen movement as an empty show
        out.push(Operation::new("Tj", vec![Object::String(Vec::new(), StringFormat::Literal)]));
    }
    out
}

/// Apply `items` (located on `target`) and write the target back.
fn apply(doc: &mut Document, target: &Target, ops: &[Operation], it: &Interpreted, f: &Flat, items: &[Located], opts: &Options, cache: &mut FontCache, source: &dyn FontSource) -> Vec<Edit> {
    let mut fonts = it.fonts.clone();
    let mut planned = plan(it, f, items, target, &fonts);
    if !planned.missing.is_empty() {
        // add the missing letters from the same font on this device, then plan again
        let mut grown: HashMap<Vec<u8>, Result<(), String>> = HashMap::new();
        for (name, chars) in &planned.missing {
            let font = fonts[name].clone();
            let r = crate::extend::extend(doc, &font, chars, source);
            if r.is_ok() {
                if let Some(id) = font.id {
                    cache.forget(id);
                    if let Some(nf) = Font::load(doc, &Object::Reference(id)) {
                        fonts.insert(name.clone(), Rc::new(nf));
                    }
                }
            }
            grown.insert(name.clone(), r);
        }
        let before = planned.missing_in.clone();
        planned = plan(it, f, items, target, &fonts);
        for (k, name) in before {
            match grown.get(&name) {
                Some(Ok(())) if planned.edits[k].success => planned.edits[k].font_action = "extended".into(),
                Some(Err(why)) => planned.edits[k].warnings.push(why.clone()),
                _ => {}
            }
        }
    }
    if planned.ops.is_empty() {
        return planned.edits;
    }
    let mut widths = HashMap::new();
    let mut out: Vec<Operation> = Vec::with_capacity(ops.len() + 8);
    for (i, op) in ops.iter().enumerate() {
        match planned.ops.get(&i) {
            Some(edits) => {
                let g = it.glyphs.iter().find(|g| g.op == i).unwrap();
                let font = fonts.get(&g.font).unwrap();
                out.extend(rebuild(op, i, it, font, edits, opts, &mut widths));
            }
            None => out.push(op.clone()),
        }
    }
    for (item, w) in widths {
        let g = &it.glyphs[f.map[items[item].start..items[item].end].iter().flatten().next().copied().unwrap_or(0)];
        planned.edits[item].width_change = w * (g.width / g.adv.abs().max(1e-9));
    }
    if let Err(e) = target.write(doc, out) {
        for ed in planned.edits.iter_mut().filter(|e| e.success) {
            ed.success = false;
            ed.font_action = "failed".into();
            ed.warnings.push(e.clone());
        }
    }
    planned.edits
}

fn replace_strings(doc: &mut Document, rules: &[Rule], opts: &Options, errors: &mut Vec<String>) -> Vec<(String, String, String)> {
    let mut changes = Vec::new();
    let failed = std::cell::RefCell::new(Vec::<String>::new());
    let change = |obj: &mut Object, place: String, changes: &mut Vec<(String, String, String)>| {
        if let Object::String(bytes, fmt) = obj {
            let old = pdf::text_string(bytes);
            let new = match rules::apply_text(&old, rules) {
                Ok(n) => n,
                Err(e) => {
                    failed.borrow_mut().push(e);
                    return;
                }
            };
            if new != old {
                *bytes = pdf::to_text_string(&new);
                *fmt = StringFormat::Literal;
                changes.push((place, old, new));
            }
        }
    };
    // annotations: field values and comment text
    let pages: Vec<_> = doc.get_pages().into_values().collect();
    for (i, pid) in pages.iter().enumerate() {
        let annots: Vec<lopdf::ObjectId> = doc
            .get_dictionary(*pid)
            .ok()
            .and_then(|d| pdf::get_array(doc, d, b"Annots"))
            .map(|a| a.iter().filter_map(pdf::ref_id).collect())
            .unwrap_or_default();
        for aid in annots {
            let Ok(ad) = doc.get_dictionary_mut(aid) else { continue };
            let kind = match ad.get(b"Subtype") {
                Ok(Object::Name(n)) => String::from_utf8_lossy(n).into_owned(),
                _ => "Annot".into(),
            };
            for key in [&b"V"[..], b"Contents", b"RC"] {
                if let Ok(v) = ad.get_mut(key) {
                    change(v, format!("page {} {kind} /{}", i + 1, String::from_utf8_lossy(key)), &mut changes);
                }
            }
        }
    }
    // form fields (values live on the field dictionaries)
    let mut stack: Vec<lopdf::ObjectId> = doc
        .catalog()
        .ok()
        .and_then(|c| pdf::get_dict(doc, c, b"AcroForm"))
        .and_then(|a| pdf::get_array(doc, a, b"Fields"))
        .map(|f| f.iter().filter_map(pdf::ref_id).collect())
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Ok(fd) = doc.get_dictionary_mut(id) else { continue };
        if let Ok(Object::Array(kids)) = fd.get(b"Kids") {
            stack.extend(kids.iter().filter_map(pdf::ref_id));
        }
        let name = match fd.get(b"T") {
            Ok(Object::String(b, _)) => pdf::text_string(b),
            _ => "?".into(),
        };
        for key in [&b"V"[..], b"DV"] {
            if let Ok(v) = fd.get_mut(key) {
                change(v, format!("form field {name:?} /{}", String::from_utf8_lossy(key)), &mut changes);
            }
        }
    }
    if opts.metadata {
        if let Ok(Object::Reference(info)) = doc.trailer.get(b"Info").cloned() {
            if let Ok(d) = doc.get_dictionary_mut(info) {
                let keys: Vec<Vec<u8>> = d.iter().map(|(k, _)| k.clone()).collect();
                for k in keys {
                    if let Ok(v) = d.get_mut(&k) {
                        change(v, format!("Info /{}", String::from_utf8_lossy(&k)), &mut changes);
                    }
                }
            }
        }
        changes.extend(crate::xmp::replace(doc, rules, errors));
    }
    errors.extend(failed.into_inner());
    changes
}

/// Replace every match of `rules` in the document (pages, shared elements,
/// form fields, comments, and metadata when `opts.metadata`).
pub fn replace_all(doc: &mut Document, rules: &[Rule], opts: &Options, source: &dyn FontSource) -> Outcome {
    let mut cache = FontCache::default();
    let mut edits = Vec::new();
    let mut errors = Vec::new();
    for target in targets::targets(doc) {
        let Ok(ops) = target.operations(doc) else {
            continue;
        };
        let it = interpret(doc, &ops, target.resources.as_ref(), &mut cache, IDENTITY);
        let f = locate::flat(&it);
        let items = match locate::find(&it, &f, rules) {
            Ok(i) => i,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        if items.is_empty() {
            continue;
        }
        edits.extend(apply(doc, &target, &ops, &it, &f, &items, opts, &mut cache, source));
    }
    let metadata = replace_strings(doc, rules, opts, &mut errors);
    errors.sort();
    errors.dedup();
    Outcome { edits, metadata, errors }
}

// ── editing whole lines (the editor) ───────────────────────────────────

#[derive(Debug, Clone)]
pub struct LineEdit {
    /// `lines::Line::id` from the same version of the document
    pub line_id: String,
    /// the line's text as the editor showed it (must still read so)
    pub old: String,
    /// the whole new line ("" deletes its text)
    pub new: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    /// the line is gone or reads differently: reload
    Stale(String),
    /// the same line twice in one save
    Twice(String),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stale(_) => write!(f, "this line changed since the editor loaded it; reload the page"),
            Self::Twice(_) => write!(f, "a line can be edited only once per save"),
        }
    }
}

/// The changed middle of an edited line as one match, None if unchanged.
fn line_item(f: &Flat, it: &Interpreted, e: &LineEdit, index: usize) -> Result<Option<Located>, EditError> {
    let mut parts = e.line_id.rsplitn(3, '|');
    let (k1, k0) = (parts.next(), parts.next());
    let (Some(k0), Some(k1)) = (k0, k1) else { return Err(EditError::Stale(e.line_id.clone())) };
    let span = crate::lines::spans(f).into_iter().find(|&(lo, hi)| {
        let gl: Vec<usize> = (lo..hi).filter_map(|i| f.map[i]).collect();
        !gl.is_empty()
            && crate::lines::glyph_key(&it.glyphs[gl[0]]) == k0
            && crate::lines::glyph_key(&it.glyphs[*gl.last().unwrap()]) == k1
            && f.text(lo, hi) == e.old
    });
    let Some((lo, hi)) = span else { return Err(EditError::Stale(e.line_id.clone())) };
    if e.old == e.new {
        return Ok(None);
    }
    let (old, new): (Vec<char>, Vec<char>) = (e.old.chars().collect(), e.new.chars().collect());
    let mut p = 0;
    while p < old.len().min(new.len()) && old[p] == new[p] {
        p += 1;
    }
    let mut s = 0;
    while s < old.len().min(new.len()) - p && old[old.len() - 1 - s] == new[new.len() - 1 - s] {
        s += 1;
    }
    let (mut start, mut end) = (lo + p, hi - s);
    let (mut ns, mut ne) = (p, new.len() - s);
    // anchor on a real glyph: widen a pure insertion by its neighbours, earlier ones first
    while !(start..end).any(|i| f.map[i].is_some()) {
        if start > lo {
            start -= 1;
            ns -= 1;
        } else {
            end += 1;
            ne += 1;
        }
    }
    Ok(Some(Located { rule: index, new: new[ns..ne].iter().collect(), start, end }))
}

/// Retype or delete whole lines in place. Only the part of each line that
/// differs is rewritten; `Edit::rule` is the index into `edits`. A line in a
/// shared element changes on every page drawing it. Nothing is changed when
/// any line is stale.
pub fn edit_lines(doc: &mut Document, edits: &[LineEdit], opts: &Options, source: &dyn FontSource) -> Result<Vec<Edit>, EditError> {
    let mut seen = std::collections::HashSet::new();
    for e in edits {
        if !seen.insert(&e.line_id) {
            return Err(EditError::Twice(e.line_id.clone()));
        }
    }
    let mut by_label: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, e) in edits.iter().enumerate() {
        by_label.entry(e.line_id.split('|').next().unwrap_or("").to_string()).or_default().push(i);
    }
    let mut cache = FontCache::default();
    let mut work = Vec::new();
    for t in targets::targets(doc) {
        let Some(wanted) = by_label.remove(&t.label) else { continue };
        let Some(r) = crate::lines::read(doc, t, &mut cache) else { return Err(EditError::Stale(edits[wanted[0]].line_id.clone())) };
        let mut items = Vec::new();
        for i in wanted {
            if let Some(it) = line_item(&r.flat, &r.it, &edits[i], i)? {
                items.push(it);
            }
        }
        items.sort_by_key(|i| i.start);
        work.push((r, items));
    }
    if let Some((_, v)) = by_label.into_iter().next() {
        return Err(EditError::Stale(edits[v[0]].line_id.clone()));
    }
    let mut out = Vec::new();
    for (r, items) in work {
        if !items.is_empty() {
            out.extend(apply(doc, &r.target, &r.ops, &r.it, &r.flat, &items, opts, &mut cache, source));
        }
    }
    out.sort_by_key(|e| e.rule);
    Ok(out)
}
