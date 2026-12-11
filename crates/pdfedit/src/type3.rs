//! Type3 fonts (Chrome/Skia, matplotlib, …) draw each glyph with a small
//! content stream. Missing glyphs are added from the installed font they were
//! made from, after proving it is that font: every existing glyph's advance
//! and bounds must match (Skia names glyphs /g<hex gid>).
use std::collections::{BTreeMap, HashMap};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{GlyphId, MetadataProvider};

use crate::font::{Font, parse_to_unicode, write_to_unicode};
use crate::pdf;
use crate::replace::FontSource;

const TOL: f64 = 1.01;

#[derive(Default)]
struct Bounds {
    b: Option<[f64; 4]>,
    cur: (f64, f64),
    ops: Vec<String>,
    scale: f64,
}

fn fmt(v: f64) -> String {
    let r = (v * 1e6).round() / 1e6;
    if r == r.trunc() { format!("{}", r as i64) } else { format!("{r}").trim_end_matches('0').to_string() }
}

impl Bounds {
    fn add(&mut self, x: f64, y: f64) {
        let b = self.b.get_or_insert([x, y, x, y]);
        b[0] = b[0].min(x);
        b[1] = b[1].min(y);
        b[2] = b[2].max(x);
        b[3] = b[3].max(y);
    }
    fn pt(&self, x: f64, y: f64) -> String {
        format!("{} {}", fmt(x * self.scale), fmt(-y * self.scale))
    }
    /// extrema of a cubic along one axis
    fn cubic_ext(p0: f64, p1: f64, p2: f64, p3: f64) -> Vec<f64> {
        let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
        let b = 2.0 * (p0 - 2.0 * p1 + p2);
        let c = p1 - p0;
        let mut ts = Vec::new();
        if a.abs() < 1e-12 {
            if b.abs() > 1e-12 {
                ts.push(-c / b);
            }
        } else {
            let d = b * b - 4.0 * a * c;
            if d >= 0.0 {
                ts.push((-b + d.sqrt()) / (2.0 * a));
                ts.push((-b - d.sqrt()) / (2.0 * a));
            }
        }
        ts.into_iter().filter(|t| *t > 0.0 && *t < 1.0).collect()
    }
}

impl OutlinePen for Bounds {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = (x as f64, y as f64);
        self.add(x, y);
        self.cur = (x, y);
        self.ops.push(format!("{} m", self.pt(x, y)));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = (x as f64, y as f64);
        self.add(x, y);
        self.cur = (x, y);
        self.ops.push(format!("{} l", self.pt(x, y)));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (p0, p1, p2) = (self.cur, (cx as f64, cy as f64), (x as f64, y as f64));
        let c1 = (p0.0 + 2.0 / 3.0 * (p1.0 - p0.0), p0.1 + 2.0 / 3.0 * (p1.1 - p0.1));
        let c2 = (p2.0 + 2.0 / 3.0 * (p1.0 - p2.0), p2.1 + 2.0 / 3.0 * (p1.1 - p2.1));
        self.curve_to(c1.0 as f32, c1.1 as f32, c2.0 as f32, c2.1 as f32, x, y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let p = [self.cur, (cx0 as f64, cy0 as f64), (cx1 as f64, cy1 as f64), (x as f64, y as f64)];
        let at = |t: f64, k: usize| -> f64 {
            let v = |i: usize| if k == 0 { p[i].0 } else { p[i].1 };
            let u = 1.0 - t;
            u * u * u * v(0) + 3.0 * u * u * t * v(1) + 3.0 * u * t * t * v(2) + t * t * t * v(3)
        };
        for t in Self::cubic_ext(p[0].0, p[1].0, p[2].0, p[3].0) {
            self.add(at(t, 0), at(t, 1));
        }
        for t in Self::cubic_ext(p[0].1, p[1].1, p[2].1, p[3].1) {
            self.add(at(t, 0), at(t, 1));
        }
        self.add(p[3].0, p[3].1);
        self.ops.push(format!("{} {} {} c", self.pt(p[1].0, p[1].1), self.pt(p[2].0, p[2].1), self.pt(p[3].0, p[3].1)));
        self.cur = p[3];
    }
    fn close(&mut self) {
        self.ops.push("h".into());
    }
}

/// Does code `c` of a Type3 font draw anything?
pub fn draws(data: &[u8]) -> bool {
    let s = String::from_utf8_lossy(data);
    let body = s.split_once("d1").or_else(|| s.split_once("d0")).map(|(_, b)| b).unwrap_or(&s);
    body.split_whitespace().any(|t| matches!(t, "l" | "c" | "v" | "y" | "re" | "Do" | "BI" | "Tj" | "TJ"))
}

fn d1(data: &[u8]) -> Option<[f64; 6]> {
    let s = String::from_utf8_lossy(data);
    let head = s.split("d1").next()?;
    if !s.contains("d1") {
        return None;
    }
    let v: Vec<f64> = head.split_whitespace().rev().take(6).filter_map(|t| t.parse().ok()).collect();
    (v.len() == 6).then(|| [v[5], v[4], v[3], v[2], v[1], v[0]])
}

struct Source<'a> {
    font: skrifa::FontRef<'a>,
    loc: skrifa::instance::Location,
}

impl Source<'_> {
    fn glyph(&self, gid: u32, scale: f64) -> Option<(f64, Option<[f64; 4]>, Vec<String>)> {
        let g = self.font.outline_glyphs().get(GlyphId::new(gid))?;
        let mut pen = Bounds { scale, ..Default::default() };
        let loc = LocationRef::from(&self.loc);
        g.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).ok()?;
        let adv = self.font.glyph_metrics(Size::unscaled(), loc).advance_width(GlyphId::new(gid))? as f64 * scale;
        let b = pen.b.map(|b| [b[0] * scale, -b[3] * scale, b[2] * scale, -b[1] * scale]);
        Some((adv, b, pen.ops))
    }
}

fn gid_of(name: &[u8]) -> Option<u32> {
    let s = std::str::from_utf8(name).ok()?;
    u32::from_str_radix(s.strip_prefix('g')?, 16).ok()
}

/// Add glyphs for `missing` to the Type3 font `font`.
pub fn extend(doc: &mut Document, font: &Font, missing: &[char], source: &dyn FontSource) -> Result<(), String> {
    let id = font.id.ok_or("this Type3 font is written inline")?;
    let fd = doc.get_dictionary(id).map_err(|e| e.to_string())?.clone();
    let fm = font.font_matrix;
    if fm[1].abs() > 1e-9 || fm[2].abs() > 1e-9 || (fm[0].abs() - fm[3].abs()).abs() > 1e-9 || fm[3] >= 0.0 {
        return Err("this Type3 font has a matrix letters can't be added to".into());
    }
    let desc = pdf::get_dict(doc, &fd, b"FontDescriptor").ok_or("this Type3 font doesn't name the font it was made from")?;
    let full_name = pdf::get_name(doc, desc, b"FontName").map(|n| String::from_utf8_lossy(n).into_owned()).ok_or("this Type3 font doesn't name the font it was made from")?;
    let name = crate::font::strip_subset(&full_name).to_string();
    let weight = pdf::get_num(doc, desc, b"FontWeight").unwrap_or(400.0);
    let data = source.find(&name).ok_or(format!("needs the font {name}, which is not on this device"))?;
    if let Some(why) = crate::extend::embedding_forbidden(&data) {
        return Err(why);
    }
    let sf = skrifa::FontRef::new(&data).map_err(|e| format!("the font file for {name} can't be read ({e})"))?;
    let axes = sf.axes();
    let loc = if axes.iter().any(|a| a.tag() == skrifa::Tag::new(b"wght")) {
        axes.location([("wght", weight as f32)])
    } else {
        axes.location(std::iter::empty::<(&str, f32)>())
    };
    let upem = read_fonts::TableProvider::head(&sf).map_err(|e| e.to_string())?.units_per_em() as f64;
    let src = Source { font: sf.clone(), loc };
    let scale = (1.0 / fm[0].abs()) / upem;
    // proof
    let procs = pdf::get_dict(doc, &fd, b"CharProcs").ok_or("this Type3 font has no glyphs")?.clone();
    let mut checked = 0;
    for (pname, obj) in procs.iter() {
        let gid = gid_of(pname).ok_or("this Type3 font's glyph names don't say which letters they are")?;
        let Some(data) = pdf::stream_data(doc, obj) else { continue };
        let Some(m) = d1(&data) else { continue };
        let (adv, b, _) = src.glyph(gid, scale).ok_or(format!("the font {name} on this device isn't the one this PDF was made with"))?;
        if (adv - m[0]).abs() > TOL {
            return Err(format!("the font {name} on this device isn't the one this PDF was made with (a letter's width differs)"));
        }
        if let Some(b) = b {
            if m[2..] != [0.0; 4] && b.iter().zip(&m[2..]).any(|(a, c)| (a - c).abs() > TOL + 1.0) {
                return Err(format!("the font {name} on this device isn't the one this PDF was made with (a letter's shape differs)"));
            }
        }
        checked += 1;
    }
    if checked == 0 {
        return Err(format!("nothing in the PDF to check the font {name} against"));
    }
    let siblings = sibling_procs(doc, id, &full_name, weight, &fm);
    // codes in use
    let mut tu: BTreeMap<u32, String> = fd
        .get(b"ToUnicode")
        .ok()
        .and_then(|o| pdf::stream_data(doc, o))
        .map(|d| parse_to_unicode(&d).map)
        .unwrap_or_default();
    let mut diffs: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    if let Some(ed) = pdf::get_dict(doc, &fd, b"Encoding") {
        if let Some(arr) = pdf::get_array(doc, ed, b"Differences") {
            let mut code = 0u32;
            for o in arr {
                match pdf::resolve(doc, o) {
                    Object::Integer(i) => code = *i as u32,
                    Object::Name(n) => {
                        diffs.insert(code, n.clone());
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    let mut first = pdf::get_num(doc, &fd, b"FirstChar").unwrap_or(0.0) as u32;
    let mut last = pdf::get_num(doc, &fd, b"LastChar").unwrap_or(0.0) as u32;
    let mut widths = pdf::get_array(doc, &fd, b"Widths").map(|w| pdf::nums(doc, w)).unwrap_or_default();
    let mut new_procs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let charmap = sf.charmap();
    for &ch in missing {
        let gid = charmap.map(ch).ok_or(format!("the font {name} has no {ch:?} either"))?.to_u32();
        let pname = format!("g{gid:X}").into_bytes();
        let used = |c: &u32| diffs.contains_key(c) || tu.contains_key(c);
        let code = ((last + 1).max(1)..256).chain(1..256).find(|c| !used(c)).ok_or("no free character code left in this Type3 font")?;
        if !procs.has(&pname) && !new_procs.iter().any(|(n, _)| *n == pname) {
            let body = match siblings.get(&pname) {
                Some(d) => d.clone(),
                None => {
                    let (adv, b, ops) = src.glyph(gid, scale).ok_or(format!("the font {name} has no {ch:?}"))?;
                    let b = b.unwrap_or([0.0; 4]);
                    let mut s = format!("{} 0 {} {} {} {} d1\n", fmt(adv), fmt(b[0]), fmt(b[1]), fmt(b[2]), fmt(b[3]));
                    s += &ops.join("\n");
                    s += if ops.is_empty() { "\n" } else { "\nf\n" };
                    s.into_bytes()
                }
            };
            new_procs.push((pname.clone(), body));
        }
        let (adv, _, _) = src.glyph(gid, scale).ok_or(format!("the font {name} has no {ch:?}"))?;
        if widths.is_empty() {
            first = code;
        }
        if code < first {
            let mut v = vec![0.0; (first - code) as usize];
            v.extend(widths);
            widths = v;
            first = code;
        }
        while (first as usize + widths.len()) <= code as usize {
            widths.push(0.0);
        }
        widths[(code - first) as usize] = (adv * 1000.0).round() / 1000.0;
        last = last.max(code);
        diffs.insert(code, pname);
        tu.insert(code, ch.to_string());
    }
    // write
    let mut proc_ids: Vec<(Vec<u8>, ObjectId)> = Vec::new();
    for (n, body) in new_procs {
        let mut s = Stream::new(Dictionary::new(), body);
        let _ = s.compress();
        proc_ids.push((n, doc.add_object(s)));
    }
    let mut tus = Stream::new(Dictionary::new(), write_to_unicode(&tu, 1));
    let _ = tus.compress();
    let tu_id = doc.add_object(tus);
    let mut arr: Vec<Object> = Vec::new();
    let mut prev: i64 = -2;
    for (code, n) in &diffs {
        if *code as i64 != prev + 1 {
            arr.push(Object::Integer(*code as i64));
        }
        arr.push(Object::Name(n.clone()));
        prev = *code as i64;
    }
    let mut ed = pdf::get_dict(doc, &fd, b"Encoding").cloned().unwrap_or_default();
    ed.set("Type", Object::Name(b"Encoding".to_vec()));
    ed.set("Differences", Object::Array(arr));
    let procs_ref = fd.get(b"CharProcs").ok().and_then(pdf::ref_id);
    let fdm = doc.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    fdm.set("FirstChar", Object::Integer(first as i64));
    fdm.set("LastChar", Object::Integer(last as i64));
    fdm.set("Widths", Object::Array(widths.into_iter().map(Object::Real).collect()));
    fdm.set("Encoding", Object::Dictionary(ed));
    fdm.set("ToUnicode", Object::Reference(tu_id));
    let target: &mut Dictionary = match procs_ref {
        Some(r) => doc.get_dictionary_mut(r).map_err(|e| e.to_string())?,
        None => match doc.get_dictionary_mut(id).map_err(|e| e.to_string())?.get_mut(b"CharProcs") {
            Ok(Object::Dictionary(d)) => d,
            _ => return Err("this Type3 font's glyphs can't be changed".into()),
        },
    };
    for (n, pid) in proc_ids {
        target.set(n, Object::Reference(pid));
    }
    Ok(())
}

/// Glyph procedures of other Type3 fonts made from the same font with the same
/// matrix (producers split one font into several): copying these is exact.
fn sibling_procs(doc: &Document, me: ObjectId, name: &str, weight: f64, fm: &[f64; 6]) -> HashMap<Vec<u8>, Vec<u8>> {
    let mut out = HashMap::new();
    for (id, obj) in doc.objects.iter() {
        if *id == me {
            continue;
        }
        let Object::Dictionary(d) = obj else { continue };
        if pdf::get_name(doc, d, b"Subtype") != Some(b"Type3") {
            continue;
        }
        // the same instance: same full name (the prefix tells weights apart) and weight
        let fd = pdf::get_dict(doc, d, b"FontDescriptor");
        let same_name = fd.and_then(|fd| pdf::get_name(doc, fd, b"FontName")).is_some_and(|n| n == name.as_bytes())
            && fd.and_then(|fd| pdf::get_num(doc, fd, b"FontWeight")).unwrap_or(400.0) == weight;
        let m = pdf::get_array(doc, d, b"FontMatrix").map(|a| pdf::nums(doc, a)).unwrap_or_default();
        if !same_name || m.len() != 6 || m.iter().zip(fm).any(|(a, b)| (a - b).abs() > 1e-12) {
            continue;
        }
        if let Some(procs) = pdf::get_dict(doc, d, b"CharProcs") {
            for (n, o) in procs.iter() {
                if let Some(data) = pdf::stream_data(doc, o) {
                    out.entry(n.clone()).or_insert(data);
                }
            }
        }
    }
    out
}
