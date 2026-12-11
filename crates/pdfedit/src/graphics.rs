//! Graphics for the editor: images, ink, lines, rectangles, ellipses,
//! highlights and white-out, plus moving, resizing and deleting existing images.
//!
//! New items are appended to the page, each in its own q … Q, with new
//! resources only (shared resources are copied onto the page first), so
//! existing drawing is never rewritten. Moving or deleting an existing image
//! rewrites only that image's Do: wrapped in q <M> cm … Q, or removed. An image
//! inside a shared element changes wherever the element is drawn.
//! Coordinates are view space; images are placed upright on the shown page.
use std::collections::{BTreeMap, HashMap};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::interp::{IDENTITY, Matrix, apply, invert, mul};
use crate::lines::{form_placements, view_matrix};
use crate::pdf;
use crate::targets::{self, Source, Target};

pub const MAX_POINTS: usize = 5000;
pub const MAX_STROKES: usize = 200;
pub const MAX_IMAGE_PIXELS: u64 = 8000 * 8000;
const KAPPA: f64 = 0.552_284_749_8;
pub const IN_FORM_NOTE: &str = "this image is part of an element drawn in several places; it changes everywhere";
pub const STILL_IN_FILE: &str = "the deleted picture is no longer shown, but its data is still in the file (another element uses the same picture list)";
pub const WHITEOUT_NOTE: &str = "white-out hides what's under it but doesn't remove it: the text is still in the file";

/// Pixels for a new image, decoded by the browser.
#[derive(Debug, Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// straight RGBA, width × height × 4
    pub rgba: Vec<u8>,
    /// the original JPEG, kept as is when it needs no resizing and has no transparency
    pub jpeg: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Image(Picture),
    Ink,
    Line,
    Rect,
    Ellipse,
    Highlight,
    Whiteout,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub kind: Kind,
    pub page: usize,
    /// view space
    pub rect: Option<[f64; 4]>,
    /// ink: strokes of points; line: one stroke of two points (view space)
    pub points: Vec<Vec<[f64; 2]>>,
    pub color: [f64; 3],
    pub width: f64,
    pub fill: Option<[f64; 3]>,
    pub opacity: f64,
}

#[derive(Debug, Clone, Default)]
pub struct GResult {
    pub ok: bool,
    /// what may change, view space
    pub rect: Option<[f64; 4]>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    /// image edits: every (page, rect) that changes
    pub changed: Vec<(usize, [f64; 4])>,
    /// change in each page's number of drawn images
    pub delta: HashMap<usize, i64>,
}

fn num(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" { "0".into() } else { s.into() }
}

fn rgb(c: &[f64; 3]) -> String {
    c.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ")
}

fn color_ok(c: &[f64; 3]) -> bool {
    c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}

/// Add `obj` under /Resources/<category> with a fresh name (copy-on-write).
fn resource(doc: &mut Document, page: ObjectId, category: &str, obj: Object, prefix: &str) -> Result<String, String> {
    let mut res = targets::page_resources(doc, page).unwrap_or_default();
    let mut group = pdf::get_dict(doc, &res, category.as_bytes()).cloned().unwrap_or_default();
    let mut n = 1;
    while group.has(format!("{prefix}{n}").as_bytes()) {
        n += 1;
    }
    let name = format!("{prefix}{n}");
    group.set(name.as_bytes(), obj);
    res.set(category, Object::Dictionary(group));
    doc.get_dictionary_mut(page).map_err(|e| e.to_string())?.set("Resources", Object::Dictionary(res));
    Ok(name)
}

fn image_xobject(doc: &mut Document, p: &Picture) -> Result<ObjectId, String> {
    if p.width == 0 || p.height == 0 || p.rgba.len() != (p.width as usize * p.height as usize * 4) {
        return Err("this file is not an image that can be read".into());
    }
    if p.width as u64 * p.height as u64 > MAX_IMAGE_PIXELS {
        return Err("the image is too large (at most 8000 × 8000 pixels)".into());
    }
    let has_alpha = p.rgba.chunks(4).any(|c| c[3] != 255);
    let mut d = Dictionary::new();
    d.set("Type", Object::Name(b"XObject".to_vec()));
    d.set("Subtype", Object::Name(b"Image".to_vec()));
    d.set("Width", Object::Integer(p.width as i64));
    d.set("Height", Object::Integer(p.height as i64));
    d.set("BitsPerComponent", Object::Integer(8));
    d.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    if let (Some(jpeg), false) = (&p.jpeg, has_alpha) {
        d.set("Filter", Object::Name(b"DCTDecode".to_vec()));
        return Ok(doc.add_object(Stream::new(d, jpeg.clone())));
    }
    let rgb: Vec<u8> = p.rgba.chunks(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    if has_alpha {
        let mut md = Dictionary::new();
        md.set("Type", Object::Name(b"XObject".to_vec()));
        md.set("Subtype", Object::Name(b"Image".to_vec()));
        md.set("Width", Object::Integer(p.width as i64));
        md.set("Height", Object::Integer(p.height as i64));
        md.set("BitsPerComponent", Object::Integer(8));
        md.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        let mut ms = Stream::new(md, p.rgba.chunks(4).map(|c| c[3]).collect());
        let _ = ms.compress();
        let mid = doc.add_object(ms);
        d.set("SMask", Object::Reference(mid));
    }
    let mut s = Stream::new(d, rgb);
    let _ = s.compress();
    Ok(doc.add_object(s))
}

/// Maps the image unit square onto `r` (view space) so it reads upright, in user space.
fn upright(to_user: &Matrix, r: &[f64; 4]) -> Matrix {
    let p00 = apply(to_user, r[0], r[3]);
    let p10 = apply(to_user, r[2], r[3]);
    let p01 = apply(to_user, r[0], r[1]);
    [p10.0 - p00.0, p10.1 - p00.1, p01.0 - p00.0, p01.1 - p00.1, p00.0, p00.1]
}

fn invalid(item: &Item, n_pages: usize, vw: f64, vh: f64) -> Option<String> {
    if item.page >= n_pages {
        return Some("no such page".into());
    }
    let (mx, my) = (vw * 0.1, vh * 0.1);
    let inside = |x: f64, y: f64| x.is_finite() && y.is_finite() && x >= -mx && y >= -my && x <= vw + mx && y <= vh + my;
    if !color_ok(&item.color) || item.fill.is_some_and(|f| !color_ok(&f)) {
        return Some("the colour must be three numbers from 0 to 1".into());
    }
    if !(item.width.is_finite() && (0.1..=50.0).contains(&item.width) && item.opacity > 0.0 && item.opacity <= 1.0) {
        return Some("the line width or opacity is out of range".into());
    }
    match item.kind {
        Kind::Ink | Kind::Line => {
            if item.points.is_empty() || item.points.len() > MAX_STROKES {
                return Some("the drawing has no strokes, or too many".into());
            }
            for s in &item.points {
                if s.len() < 2 || s.len() > MAX_POINTS {
                    return Some("a stroke needs 2 to 5000 points".into());
                }
                if s.iter().any(|p| !inside(p[0], p[1])) {
                    return Some("a point of the drawing is outside the page".into());
                }
            }
            if matches!(item.kind, Kind::Line) && (item.points.len() != 1 || item.points[0].len() != 2) {
                return Some("a line needs exactly two points".into());
            }
            None
        }
        _ => match item.rect {
            Some(r) if r[0] < r[2] && r[1] < r[3] && inside(r[0], r[1]) && inside(r[2], r[3]) => None,
            _ => Some("the box is outside the page".into()),
        },
    }
}

fn path(to_user: &Matrix, pts: &[[f64; 2]], close: bool) -> String {
    let mut out = Vec::new();
    for (i, p) in pts.iter().enumerate() {
        let (x, y) = apply(to_user, p[0], p[1]);
        out.push(format!("{} {} {}", num(x), num(y), if i == 0 { "m" } else { "l" }));
    }
    if close {
        out.push("h".into());
    }
    out.join("\n")
}

/// Content for one item and the view-space rect it may change.
fn draw(doc: &mut Document, page: ObjectId, item: &Item, to_user: &Matrix) -> Result<(String, [f64; 4]), String> {
    let w = item.width;
    match &item.kind {
        Kind::Ink | Kind::Line => {
            let mut cmds = vec!["q".to_string(), format!("{} RG", rgb(&item.color)), format!("{} w 1 J 1 j", num(w))];
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for s in &item.points {
                cmds.push(path(to_user, s, false) + "\nS");
                for p in s {
                    (x0, y0, x1, y1) = (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1]));
                }
            }
            cmds.push("Q".into());
            Ok((cmds.join("\n"), [x0 - w, y0 - w, x1 + w, y1 + w]))
        }
        Kind::Image(p) => {
            let r = item.rect.unwrap();
            let id = image_xobject(doc, p)?;
            let name = resource(doc, page, "XObject", Object::Reference(id), "PRIm")?;
            let m = upright(to_user, &r);
            Ok((format!("q\n{} cm\n/{name} Do\nQ", m.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ")), r))
        }
        kind => {
            let r = item.rect.unwrap();
            let shape = if matches!(kind, Kind::Ellipse) {
                let (cx, cy, rx, ry) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0, (r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0);
                let k = KAPPA;
                let pts = [
                    (cx + rx, cy),
                    (cx + rx, cy + k * ry),
                    (cx + k * rx, cy + ry),
                    (cx, cy + ry),
                    (cx - k * rx, cy + ry),
                    (cx - rx, cy + k * ry),
                    (cx - rx, cy),
                    (cx - rx, cy - k * ry),
                    (cx - k * rx, cy - ry),
                    (cx, cy - ry),
                    (cx + k * rx, cy - ry),
                    (cx + rx, cy - k * ry),
                    (cx + rx, cy),
                ];
                let p: Vec<(f64, f64)> = pts.iter().map(|&(x, y)| apply(to_user, x, y)).collect();
                let mut s = vec![format!("{} {} m", num(p[0].0), num(p[0].1))];
                for i in (1..13).step_by(3) {
                    s.push(format!("{} {} {} {} {} {} c", num(p[i].0), num(p[i].1), num(p[i + 1].0), num(p[i + 1].1), num(p[i + 2].0), num(p[i + 2].1)));
                }
                s.push("h".into());
                s.join("\n")
            } else {
                path(to_user, &[[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]], true)
            };
            match kind {
                Kind::Highlight => {
                    let mut gs = Dictionary::new();
                    gs.set("Type", Object::Name(b"ExtGState".to_vec()));
                    gs.set("BM", Object::Name(b"Multiply".to_vec()));
                    gs.set("ca", Object::Real(item.opacity));
                    let gid = doc.add_object(gs);
                    let name = resource(doc, page, "ExtGState", Object::Reference(gid), "PRGs")?;
                    Ok((format!("q\n/{name} gs\n{} rg\n{shape}\nf\nQ", rgb(&item.color)), r))
                }
                Kind::Whiteout => Ok((format!("q\n{} rg\n{shape}\nf\nQ", rgb(&item.color)), r)),
                _ => {
                    let mut cmds = vec!["q".to_string(), format!("{} RG", rgb(&item.color)), format!("{} w", num(w))];
                    if let Some(f) = item.fill {
                        cmds.push(format!("{} rg", rgb(&f)));
                    }
                    cmds.push(shape);
                    cmds.push(if item.fill.is_some() { "B" } else { "S" }.into());
                    cmds.push("Q".into());
                    Ok((cmds.join("\n"), [r[0] - w, r[1] - w, r[2] + w, r[3] + w]))
                }
            }
        }
    }
}

/// Draw each item on its page. One result per item; a refused item draws nothing.
pub fn add_graphics(doc: &mut Document, items: &[Item]) -> Vec<GResult> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut isolated: BTreeMap<usize, Result<(Vec<u8>, Vec<u8>), String>> = BTreeMap::new();
    let mut out = Vec::new();
    for item in items {
        let fail = |e: String| GResult { ok: false, error: Some(e), ..Default::default() };
        let Some(&pid) = pages.get(item.page) else {
            out.push(fail("no such page".into()));
            continue;
        };
        let (vm, vw, vh) = view_matrix(doc, pid);
        if let Some(why) = invalid(item, pages.len(), vw, vh) {
            out.push(fail(why));
            continue;
        }
        let iso = isolated
            .entry(item.page)
            .or_insert_with(|| {
                Content::decode(&crate::pdf::page_content(doc, pid))
                    .map_err(|_| "the page's drawing instructions can't be read".to_string())
                    .and_then(|c| crate::addtext::isolation_of(&c.operations))
            })
            .clone();
        let (before, after) = match iso {
            Ok(v) => v,
            Err(e) => {
                out.push(fail(e));
                continue;
            }
        };
        let to_user = invert(&vm).unwrap_or(IDENTITY);
        match draw(doc, pid, item, &to_user) {
            Ok((data, rect)) => {
                let mut tail = after;
                tail.extend(data.into_bytes());
                tail.push(b'\n');
                if let Err(e) = crate::addtext::add_streams_pub(doc, pid, before, tail) {
                    out.push(fail(e));
                    continue;
                }
                isolated.insert(item.page, Ok((Vec::new(), Vec::new())));
                let mut delta = HashMap::new();
                if matches!(item.kind, Kind::Image(_)) {
                    delta.insert(item.page, 1);
                }
                let warnings = if matches!(item.kind, Kind::Whiteout) { vec![WHITEOUT_NOTE.to_string()] } else { vec![] };
                out.push(GResult { ok: true, rect: Some(rect.map(|v| (v * 1000.0).round() / 1000.0)), warnings, error: None, changed: vec![(item.page, rect)], delta });
            }
            Err(e) => out.push(fail(e)),
        }
    }
    out
}

// ── existing images ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct PageImage {
    /// "{page}@{j}|{target}|{name}|{k}"
    pub id: String,
    pub page: usize,
    /// view space
    pub rect: [f64; 4],
    pub name: String,
    /// times drawn in the whole document (through this element)
    pub draws: usize,
    pub pages: Vec<usize>,
    pub note: String,
}

#[derive(Debug, Clone)]
pub enum ImageAction {
    Move([f64; 4]),
    Delete,
}

#[derive(Debug, Clone)]
pub struct ImageOp {
    pub id: String,
    pub action: ImageAction,
}

/// (operator index, name, CTM in the target's space, occurrence k) of each image the target draws.
fn target_images(doc: &Document, t: &Target, ops: &[Operation]) -> Vec<(usize, Vec<u8>, Matrix, usize)> {
    let xobjs = t.resources.as_ref().and_then(|r| pdf::get_dict(doc, r, b"XObject"));
    let mut out = Vec::new();
    let mut seen: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut ctm = IDENTITY;
    let mut stack = Vec::new();
    for (n, op) in ops.iter().enumerate() {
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
                let (Some(Object::Name(nm)), Some(x)) = (op.operands.first(), xobjs) else { continue };
                let Some(o) = x.get(nm).ok() else { continue };
                let is_image = match pdf::resolve(doc, o) {
                    Object::Stream(s) => pdf::get_name(doc, &s.dict, b"Subtype") == Some(b"Image"),
                    _ => false,
                };
                if is_image {
                    let k = *seen.get(nm).unwrap_or(&0);
                    seen.insert(nm.clone(), k + 1);
                    out.push((n, nm.clone(), ctm, k));
                }
            }
            _ => {}
        }
    }
    out
}

fn unit_rect(m: &Matrix, view: &Matrix) -> [f64; 4] {
    let mv = mul(m, view);
    let pts: Vec<(f64, f64)> = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].iter().map(|&(x, y)| apply(&mv, x, y)).collect();
    let r = [
        pts.iter().map(|p| p.0).fold(f64::MAX, f64::min),
        pts.iter().map(|p| p.1).fold(f64::MAX, f64::min),
        pts.iter().map(|p| p.0).fold(f64::MIN, f64::max),
        pts.iter().map(|p| p.1).fold(f64::MIN, f64::max),
    ];
    r.map(|v| (v * 1000.0).round() / 1000.0)
}

fn places(t: &Target, fp: &HashMap<ObjectId, Vec<(usize, Matrix)>>) -> Vec<(usize, Matrix)> {
    match t.source {
        Source::Page(_) => vec![(t.page, IDENTITY)],
        Source::Stream(id) => fp.get(&id).cloned().unwrap_or_default(),
    }
}

/// Every image drawn on `page`, by itself or inside a shared element.
pub fn page_images(doc: &Document, page: usize) -> Result<Vec<PageImage>, String> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&pid) = pages.get(page) else { return Err(format!("no page {}", page + 1)) };
    let (vm, _, _) = view_matrix(doc, pid);
    let fp = form_placements(doc, page);
    let mut out = Vec::new();
    for t in targets::targets(doc) {
        if t.label.contains("annotation") || (matches!(t.source, Source::Page(_)) && t.page != page) {
            continue;
        }
        let Ok(ops) = t.operations(doc) else { continue };
        let images = target_images(doc, &t, &ops);
        if images.is_empty() {
            continue;
        }
        let pl = places(&t, &fp);
        let on_page: Vec<Matrix> = pl.iter().filter(|(p, _)| *p == page).map(|(_, m)| *m).collect();
        let mut pgs: Vec<usize> = pl.iter().map(|(p, _)| *p).collect();
        pgs.sort();
        pgs.dedup();
        for (j, pm) in on_page.iter().enumerate() {
            for (_, name, ctm, k) in &images {
                let shared = matches!(t.source, Source::Stream(_)) && pl.len() > 1;
                out.push(PageImage {
                    id: format!("{page}@{j}|{}|{}|{k}", t.label, String::from_utf8_lossy(name)),
                    page,
                    rect: unit_rect(&mul(ctm, pm), &vm),
                    name: String::from_utf8_lossy(name).into_owned(),
                    draws: pl.len(),
                    pages: pgs.clone(),
                    note: if shared { IN_FORM_NOTE.into() } else { String::new() },
                });
            }
        }
    }
    Ok(out)
}

fn parse_id(id: &str) -> Option<(usize, usize, String, String, usize)> {
    let (head, rest) = id.split_once('|')?;
    let mut parts = rest.rsplitn(3, '|');
    let k: usize = parts.next()?.parse().ok()?;
    let name = parts.next()?.to_string();
    let label = parts.next()?.to_string();
    let (page, j) = head.split_once('@')?;
    Some((page.parse().ok()?, j.parse().ok()?, label, name, k))
}

/// Apply image moves/deletes. Each result lists every (page, rect) that
/// changes and each page's change in drawn images.
pub fn edit_images(doc: &mut Document, ops: &[ImageOp]) -> Vec<GResult> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let targets: HashMap<String, Target> = targets::targets(doc).into_iter().filter(|t| !t.label.contains("annotation")).map(|t| (t.label.clone(), t)).collect();
    let fp = form_placements(doc, 0);
    let mut plans: HashMap<String, BTreeMap<usize, Option<Matrix>>> = HashMap::new();
    let mut results = Vec::new();
    let stale = || GResult { ok: false, error: Some("this image changed since the editor loaded it".into()), ..Default::default() };
    for op in ops {
        let Some((page, j, label, name, k)) = parse_id(&op.id) else {
            results.push(GResult { ok: false, error: Some("unknown image".into()), ..Default::default() });
            continue;
        };
        let (Some(t), Some(&pid)) = (targets.get(&label), pages.get(page)) else {
            results.push(stale());
            continue;
        };
        let Ok(t_ops) = t.operations(doc) else {
            results.push(stale());
            continue;
        };
        let images = target_images(doc, t, &t_ops);
        let hit = images.iter().find(|(_, nm, _, kk)| *nm == name.as_bytes() && *kk == k).map(|(n, _, c, _)| (*n, *c));
        let pl = places(t, &fp);
        let on_page: Vec<Matrix> = pl.iter().filter(|(p, _)| *p == page).map(|(_, m)| *m).collect();
        let (Some((n, ctm)), true) = (hit, j < on_page.len()) else {
            results.push(stale());
            continue;
        };
        if plans.get(&label).is_some_and(|p| p.contains_key(&n)) {
            results.push(GResult { ok: false, error: Some("an image can be changed only once per save".into()), ..Default::default() });
            continue;
        }
        let (vm, vw, vh) = view_matrix(doc, pid);
        let c = mul(&ctm, &on_page[j]); // image space → user space
        let old = unit_rect(&c, &vm);
        let m_user = match &op.action {
            ImageAction::Delete => {
                plans.entry(label.clone()).or_default().insert(n, None);
                None
            }
            ImageAction::Move(b) => {
                let ok = b[0] < b[2] && b[1] < b[3] && b.iter().all(|v| v.is_finite()) && b[0] > -vw * 0.1 && b[1] > -vh * 0.1 && b[2] < vw * 1.1 && b[3] < vh * 1.1;
                if !ok {
                    results.push(GResult { ok: false, error: Some("the new box is outside the page".into()), ..Default::default() });
                    continue;
                }
                let to_user = invert(&vm).unwrap_or(IDENTITY);
                let (o0, o1) = (apply(&to_user, old[0], old[1]), apply(&to_user, old[2], old[3]));
                let (n0, n1) = (apply(&to_user, b[0], b[1]), apply(&to_user, b[2], b[3]));
                let (ow, oh) = (o1.0 - o0.0, o1.1 - o0.1);
                if ow.abs() < 1e-6 || oh.abs() < 1e-6 {
                    results.push(GResult { ok: false, error: Some("this image has no size and can't be moved".into()), ..Default::default() });
                    continue;
                }
                let (sx, sy) = ((n1.0 - n0.0) / ow, (n1.1 - n0.1) / oh);
                let m_page: Matrix = [sx, 0.0, 0.0, sy, n0.0 - o0.0 * sx, n0.1 - o0.1 * sy];
                // in the image's own space: C · M · C⁻¹
                let mt = mul(&mul(&c, &m_page), &invert(&c).unwrap_or(IDENTITY));
                plans.entry(label.clone()).or_default().insert(n, Some(mt));
                Some(mt)
            }
        };
        let mut r = GResult { ok: true, ..Default::default() };
        for (p, pm) in &pl {
            let cp = mul(&ctm, pm);
            let pvm = view_matrix(doc, pages[*p]).0;
            let ob = unit_rect(&cp, &pvm);
            match m_user {
                None => {
                    r.changed.push((*p, ob));
                    *r.delta.entry(*p).or_insert(0) -= 1;
                }
                Some(mt) => {
                    let nb = unit_rect(&mul(&mt, &cp), &pvm);
                    r.changed.push((*p, [ob[0].min(nb[0]), ob[1].min(nb[1]), ob[2].max(nb[2]), ob[3].max(nb[3])]));
                }
            }
        }
        r.rect = r.changed.iter().find(|(p, _)| *p == page).map(|(_, b)| *b);
        results.push(r);
    }
    for (label, plan) in plans {
        let t = &targets[&label];
        let Ok(ops) = t.operations(doc) else { continue };
        let mut out = Vec::with_capacity(ops.len() + 8);
        let mut deleted: Vec<Vec<u8>> = Vec::new();
        for (n, op) in ops.into_iter().enumerate() {
            match plan.get(&n) {
                Some(None) => {
                    if let Some(Object::Name(nm)) = op.operands.first() {
                        deleted.push(nm.clone());
                    }
                }
                Some(Some(m)) => {
                    out.push(Operation::new("q", vec![]));
                    out.push(Operation::new("cm", m.iter().map(|v| Object::Real((v * 1e6).round() / 1e6)).collect()));
                    out.push(op);
                    out.push(Operation::new("Q", vec![]));
                }
                None => out.push(op),
            }
        }
        let still_drawn: Vec<Vec<u8>> =
            out.iter().filter(|o| o.operator == "Do").filter_map(|o| o.operands.first().and_then(|n| n.as_name().ok()).map(<[u8]>::to_vec)).collect();
        if let Err(e) = t.write(doc, out) {
            results.push(GResult { ok: false, error: Some(e), ..Default::default() });
            continue;
        }
        // a deleted image that nothing draws any more leaves the file too
        deleted.retain(|n| !still_drawn.contains(n));
        deleted.sort();
        deleted.dedup();
        if !deleted.is_empty() && !unlist_images(doc, t, &deleted) {
            if let Some(r) = results.iter_mut().rev().find(|r| r.ok) {
                r.warnings.push(STILL_IN_FILE.to_string());
            }
        }
    }
    results
}

/// Take `names` out of the target's own /XObject list, so the images are no
/// longer part of the document (saving drops what nothing refers to). The list
/// is copied first when it is shared. An element without a list of its own
/// draws with this one: a name it still draws stays (the image is still shown).
/// False when a picture nothing draws any more could not be taken out.
fn unlist_images(doc: &mut Document, t: &Target, names: &[Vec<u8>]) -> bool {
    let res = match t.source {
        Source::Page(id) => match targets::page_resources(doc, id) {
            Some(r) => r,
            None => return true,
        },
        Source::Stream(id) => match doc.get_object(id) {
            Ok(Object::Stream(s)) => match pdf::get_dict(doc, &s.dict, b"Resources") {
                Some(r) => r.clone(),
                // it draws with the list of whatever draws it
                None => return false,
            },
            _ => return true,
        },
    };
    let Some(mut xobjs) = pdf::get_dict(doc, &res, b"XObject").cloned() else { return true };
    // names still drawn by elements that borrow this list
    let mut borrowed: Vec<Vec<u8>> = Vec::new();
    for (_, o) in xobjs.iter() {
        if let Object::Stream(s) = pdf::resolve(doc, o) {
            if pdf::get_name(doc, &s.dict, b"Subtype") == Some(b"Form") && !s.dict.has(b"Resources") {
                match Content::decode(&pdf::decoded(s)) {
                    Ok(c) => borrowed.extend(c.operations.iter().filter(|o| o.operator == "Do").filter_map(|o| o.operands.first().and_then(|n| n.as_name().ok()).map(<[u8]>::to_vec))),
                    // unreadable: it may draw any of them
                    Err(_) => return false,
                }
            }
        }
    }
    for n in names.iter().filter(|n| !borrowed.contains(n)) {
        xobjs.remove(n);
    }
    let mut own = res;
    own.set("XObject", Object::Dictionary(xobjs));
    match t.source {
        Source::Page(id) => {
            if let Ok(d) = doc.get_dictionary_mut(id) {
                d.set("Resources", Object::Dictionary(own));
            }
        }
        Source::Stream(id) => {
            if let Ok(Object::Stream(s)) = doc.get_object_mut(id) {
                s.dict.set("Resources", Object::Dictionary(own));
            }
        }
    }
    true
}
