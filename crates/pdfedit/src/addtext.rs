//! New text on a page, in a font the document already has.
//!
//! A font can carry new text only if what it draws can be proven: an embedded
//! TrueType font (simple or Identity-H), whose missing letters come from the
//! very same font on the device; a Type3 font, the same way; a non-embedded
//! standard font (the PDF already relies on the viewer for it). Anything else
//! is refused in plain words, never drawn in a substitute.
//!
//! The text is appended to the page as its own content stream that sets every
//! text-state parameter it relies on; existing streams are never rewritten.
//! If the page leaves graphics state behind, the old content is bracketed by
//! q … Q so the new text starts from the page's initial state.
//! Positions are view space (the page as shown, y down), like `lines`.
use std::collections::{BTreeMap, HashSet};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};

use crate::font::{Font, Kind, ProgramKind};
use crate::interp::{Matrix, apply, invert, mul};
use crate::lines::view_matrix;
use crate::pdf;
use crate::replace::FontSource;

pub const MAX_TEXT: usize = 2000;
pub const MAX_SIZE: f64 = 1000.0;
const RES_PREFIX: &str = "PRF";

const SYMBOLIC: &str = "is a symbol font with its own built-in letter codes, so typed text can't be written in it reliably";
const CFF_ONLY: &str = "is a CFF font: it can only use the letters it already has";
const NOT_EMBEDDED: &str = "is not embedded in the PDF: every viewer draws its own replacement, so new text in it can't be matched";

#[derive(Debug, Clone, PartialEq)]
pub struct DocFont {
    /// "num.gen" of the font dictionary (re-list after a save: objects may renumber)
    pub key: String,
    pub name: String,
    /// "truetype" | "type0" | "cff" | "type3" | "base14" | "other"
    pub kind: String,
    pub embedded: bool,
    pub usable: bool,
    /// why not usable, or the limit of a usable font; "" otherwise
    pub reason: String,
    /// pages whose text uses it
    pub pages: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct NewText {
    pub page: usize,
    pub font_key: String,
    pub size: f64,
    pub color: [f64; 3],
    /// baseline start, view space
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub char_spacing: f64,
    pub word_spacing: f64,
    /// percent
    pub h_scale: f64,
    pub rise: f64,
    /// exact fill operator to keep a colour space: ("g"|"rg"|"k", values)
    pub fill: Option<(String, Vec<f64>)>,
}

impl NewText {
    pub fn plain(page: usize, font_key: &str, size: f64, color: [f64; 3], x: f64, y: f64, text: &str) -> Self {
        Self {
            page,
            font_key: font_key.into(),
            size,
            color,
            x,
            y,
            text: text.into(),
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 100.0,
            rise: 0.0,
            fill: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AddResult {
    pub ok: bool,
    /// extent of the text, view space
    pub rect: Option<[f64; 4]>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

fn key_of(id: ObjectId) -> String {
    format!("{}.{}", id.0, id.1)
}

/// (name, kind, embedded, usable, reason) of a font from its structure alone.
fn classify(doc: &Document, d: &Dictionary) -> (String, String, bool, bool, String) {
    let sub = pdf::get_name(doc, d, b"Subtype").unwrap_or(b"");
    let base = pdf::get_name(doc, d, b"BaseFont").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    let name = crate::font::strip_subset(&base).to_string();
    if sub == b"Type3" {
        let fname = pdf::get_dict(doc, d, b"FontDescriptor")
            .and_then(|fd| pdf::get_name(doc, fd, b"FontName"))
            .map(|n| crate::font::strip_subset(&String::from_utf8_lossy(n)).to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| if name.is_empty() { "Type3 font".into() } else { name.clone() });
        if pdf::get_dict(doc, d, b"CharProcs").is_none() {
            return (fname, "type3".into(), true, false, "this Type3 font has no letter drawings".into());
        }
        return (fname, "type3".into(), true, true, String::new());
    }
    let holder = if sub == b"Type0" {
        match pdf::get_array(doc, d, b"DescendantFonts").and_then(|a| a.first()).and_then(|o| pdf::dict(doc, o)) {
            Some(h) => h,
            None => return (name, "type0".into(), false, false, "this font is damaged (no descendant font)".into()),
        }
    } else {
        d
    };
    let fd = pdf::get_dict(doc, holder, b"FontDescriptor");
    let files: HashSet<&[u8]> = [&b"FontFile"[..], b"FontFile2", b"FontFile3"].into_iter().filter(|k| fd.is_some_and(|fd| fd.has(k))).collect();
    let embedded = !files.is_empty();
    if sub == b"Type0" {
        if !embedded {
            return (name.clone(), "type0".into(), false, false, format!("{name} {NOT_EMBEDDED}"));
        }
        if pdf::get_name(doc, d, b"Encoding") != Some(b"Identity-H") {
            return (name.clone(), "type0".into(), true, false, format!("{name} uses a vertical or custom character map; only horizontal Identity-H fonts can take new text"));
        }
        let cid = pdf::get_name(doc, holder, b"Subtype").unwrap_or(b"");
        if cid == b"CIDFontType2" && files.contains(&b"FontFile2"[..]) {
            return (name, "type0".into(), true, true, String::new());
        }
        if cid == b"CIDFontType0" && files.contains(&b"FontFile3"[..]) {
            return (name.clone(), "type0".into(), true, true, format!("{name} {CFF_ONLY}"));
        }
        return (name.clone(), "type0".into(), true, false, format!("{name} has an outline format that can't be checked"));
    }
    if !embedded {
        let std = matches!(
            base.as_str(),
            "Helvetica" | "Helvetica-Bold" | "Helvetica-Oblique" | "Helvetica-BoldOblique" | "Times-Roman" | "Times-Bold" | "Times-Italic"
                | "Times-BoldItalic" | "Courier" | "Courier-Bold" | "Courier-Oblique" | "Courier-BoldOblique" | "Symbol" | "ZapfDingbats"
        );
        if sub == b"Type1" && std && fd.is_none() {
            if base == "Symbol" || base == "ZapfDingbats" {
                return (name.clone(), "base14".into(), false, false, format!("{name} {SYMBOLIC}"));
            }
            return (name, "base14".into(), false, true, String::new());
        }
        let kind = if sub == b"TrueType" { "truetype" } else { "other" };
        return (name.clone(), kind.into(), false, false, format!("{name} {NOT_EMBEDDED}"));
    }
    if sub == b"TrueType" && files.contains(&b"FontFile2"[..]) {
        return (name, "truetype".into(), true, true, String::new());
    }
    let ff3 = fd.and_then(|fd| fd.get(b"FontFile3").ok()).and_then(|o| pdf::dict(doc, o)).and_then(|s| pdf::get_name(doc, s, b"Subtype"));
    if matches!(ff3, Some(b"Type1C") | Some(b"OpenType")) {
        return (name.clone(), "cff".into(), true, true, format!("{name} {CFF_ONLY}"));
    }
    (name.clone(), "other".into(), true, false, format!("{name} is a Type 1 (PostScript) font, whose letters can't be checked against your fonts"))
}

/// Every font dictionary pages and their elements use: key → (object, pages).
fn font_index(doc: &Document) -> BTreeMap<String, (ObjectId, Vec<usize>)> {
    let mut out: BTreeMap<String, (ObjectId, Vec<usize>)> = BTreeMap::new();
    for t in crate::targets::targets(doc) {
        let Some(fonts) = t.resources.as_ref().and_then(|r| pdf::get_dict(doc, r, b"Font")) else { continue };
        for (_, o) in fonts.iter() {
            if let Some(id) = pdf::ref_id(o) {
                let e = out.entry(key_of(id)).or_insert((id, Vec::new()));
                if !e.1.contains(&t.page) {
                    e.1.push(t.page);
                }
            }
        }
    }
    out
}

/// The document's fonts, usable ones first.
pub fn document_fonts(doc: &Document) -> Vec<DocFont> {
    let mut v: Vec<DocFont> = font_index(doc)
        .into_iter()
        .filter_map(|(key, (id, pages))| {
            let d = doc.get_dictionary(id).ok()?;
            let (name, kind, embedded, usable, reason) = classify(doc, d);
            Some(DocFont { key, name, kind, embedded, usable, reason, pages })
        })
        .collect();
    v.sort_by(|a, b| b.usable.cmp(&a.usable).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// Streams that give appended content the page's initial graphics state:
/// (before, after), or why the page can't take new content safely.
fn isolation(doc: &Document, page: ObjectId) -> Result<(Vec<u8>, Vec<u8>), String> {
    let ops = Content::decode(&crate::pdf::page_content(doc, page)).map_err(|_| "the page's drawing instructions can't be read".to_string())?.operations;
    isolation_of(&ops)
}

/// (before, after) streams that isolate appended content from what `ops` leave behind.
pub fn isolation_of(ops: &[Operation]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (mut depth, mut marked, mut leaks) = (0i64, 0i64, false);
    for op in ops {
        match op.operator.as_str() {
            "q" => depth += 1,
            "Q" => {
                depth -= 1;
                if depth < 0 {
                    return Err("the page's drawing instructions are unbalanced (more Q than q)".into());
                }
            }
            "BDC" | "BMC" => marked += 1,
            "EMC" => marked = (marked - 1).max(0),
            "cm" | "gs" | "W" | "W*" if depth == 0 => leaks = true,
            _ => {}
        }
    }
    let close_marked: Vec<u8> = b"\nEMC".repeat(marked as usize);
    if !leaks && depth == 0 {
        let mut after = close_marked;
        after.push(b'\n');
        return Ok((Vec::new(), after));
    }
    let mut after = close_marked;
    after.extend(b"\nQ".repeat(depth as usize + 1));
    after.push(b'\n');
    Ok((b"q\n".to_vec(), after))
}

fn num(v: f64) -> String {
    let s = format!("{v:.5}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" { "0".into() } else { s.into() }
}

/// The page's own resource name for `font`, adding it (copy-on-write: shared
/// or inherited resources are copied onto this page first).
fn resource_name(doc: &mut Document, page: ObjectId, font: ObjectId) -> Result<String, String> {
    let res = crate::targets::page_resources(doc, page).unwrap_or_default();
    if let Some(fonts) = pdf::get_dict(doc, &res, b"Font") {
        for (name, f) in fonts.iter() {
            if pdf::ref_id(f) == Some(font) {
                return Ok(String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    let mut own = res.clone();
    let mut fonts = pdf::get_dict(doc, &res, b"Font").cloned().unwrap_or_default();
    let mut n = 1;
    while fonts.has(format!("{RES_PREFIX}{n}").as_bytes()) {
        n += 1;
    }
    let name = format!("{RES_PREFIX}{n}");
    fonts.set(name.as_bytes(), Object::Reference(font));
    own.set("Font", Object::Dictionary(fonts));
    doc.get_dictionary_mut(page).map_err(|e| e.to_string())?.set("Resources", Object::Dictionary(own));
    Ok(name)
}

pub fn add_streams_pub(doc: &mut Document, page: ObjectId, before: Vec<u8>, after: Vec<u8>) -> Result<(), String> {
    add_streams(doc, page, before, after)
}

fn add_streams(doc: &mut Document, page: ObjectId, before: Vec<u8>, after: Vec<u8>) -> Result<(), String> {
    let mut contents: Vec<Object> = match doc.get_dictionary(page).map_err(|e| e.to_string())?.get(b"Contents") {
        Ok(Object::Array(a)) => a.clone(),
        Ok(o @ Object::Reference(_)) => vec![o.clone()],
        _ => Vec::new(),
    };
    let mk = |doc: &mut Document, data: Vec<u8>| {
        let mut s = Stream::new(Dictionary::new(), data);
        let _ = s.compress();
        Object::Reference(doc.add_object(s))
    };
    if !before.is_empty() {
        let r = mk(doc, before);
        contents.insert(0, r);
    }
    let r = mk(doc, after);
    contents.push(r);
    doc.get_dictionary_mut(page).map_err(|e| e.to_string())?.set("Contents", Object::Array(contents));
    Ok(())
}

/// (ascent, descent) of the text box in font sizes, never less than the editor's line box.
fn vertical(doc: &Document, id: ObjectId, font: &Font) -> (f64, f64) {
    let d = doc.get_dictionary(id).ok();
    let holder = d.and_then(|d| {
        if font.kind == Kind::Type0 {
            pdf::get_array(doc, d, b"DescendantFonts").and_then(|a| a.first()).and_then(|o| pdf::dict(doc, o))
        } else {
            Some(d)
        }
    });
    let fd = holder.and_then(|h| pdf::get_dict(doc, h, b"FontDescriptor"));
    let (mut asc, mut desc) = match fd {
        Some(fd) => (pdf::get_num(doc, fd, b"Ascent").unwrap_or(0.0) / 1000.0, -pdf::get_num(doc, fd, b"Descent").unwrap_or(0.0) / 1000.0),
        None => (0.0, 0.0),
    };
    if font.kind == Kind::Type3 {
        if let Some(b) = d.and_then(|d| pdf::get_array(doc, d, b"FontBBox")).map(|a| pdf::nums(doc, a)).filter(|v| v.len() == 4) {
            let m = font.font_matrix[3];
            asc = (b[1] * m).max(b[3] * m);
            desc = -(b[1] * m).min(b[3] * m);
        }
    }
    if asc <= 0.0 {
        (asc, desc) = (0.9, 0.1);
    }
    if asc + desc > 0.0 && asc + desc < 1.0 {
        let s = asc + desc;
        (asc, desc) = (asc / s, desc / s);
    }
    (asc.max(0.75), desc.max(0.25))
}

fn add_one(doc: &mut Document, item: &NewText, index: &BTreeMap<String, (ObjectId, Vec<usize>)>, source: &dyn FontSource, isolated: &mut BTreeMap<usize, Result<(Vec<u8>, Vec<u8>), String>>) -> AddResult {
    let fail = |e: String| AddResult { ok: false, error: Some(e), ..Default::default() };
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let Some(&page_id) = pages.get(item.page) else { return fail(format!("no page {}", item.page + 1)) };
    if item.text.trim().is_empty() {
        return fail("the text is empty".into());
    }
    if item.text.contains('\n') || item.text.chars().count() > MAX_TEXT {
        return fail(format!("new text is one line of at most {MAX_TEXT} characters"));
    }
    if !(item.size > 0.0 && item.size <= MAX_SIZE) || ![item.x, item.y, item.char_spacing, item.word_spacing, item.h_scale, item.rise].iter().all(|v| v.is_finite()) {
        return fail("the size or position isn't a usable number".into());
    }
    if !item.color.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)) {
        return fail("the colour must be three numbers from 0 to 1".into());
    }
    if !(1.0..=1000.0).contains(&item.h_scale) {
        return fail("the horizontal scale is out of range".into());
    }
    let Some(&(fid, _)) = index.get(&item.font_key) else { return fail("that font isn't in this document (reload the editor)".into()) };
    let (_, _, _, usable, reason) = classify(doc, doc.get_dictionary(fid).unwrap());
    if !usable {
        return fail(reason);
    }
    let (vm, vw, vh) = view_matrix(doc, page_id);
    if item.x < -0.5 || item.y < -0.5 || item.x > vw + 0.5 || item.y > vh + 0.5 {
        return fail("the position is outside the page".into());
    }
    let iso = isolated.entry(item.page).or_insert_with(|| isolation(doc, page_id)).clone();
    let (before, after) = match iso {
        Ok(v) => v,
        Err(e) => return fail(e),
    };
    let mut warnings = Vec::new();
    let mut font = match Font::load(doc, &Object::Reference(fid)) {
        Some(f) => f,
        None => return fail("the font can't be read".into()),
    };
    let encoded = match font.encode(&item.text) {
        Ok(b) => b,
        Err(missing) => {
            let letters: String = missing.iter().collect();
            if font.program.is_none() && font.kind != Kind::Type3 {
                return fail(format!("{} has no {letters:?}: it isn't embedded, so letters can't be added to it", font.ps_name()));
            }
            if font.program.as_ref().is_some_and(|p| p.kind != ProgramKind::TrueType) && font.kind != Kind::Type3 {
                return fail(format!("{} {CFF_ONLY} (missing {})", font.ps_name(), missing.iter().collect::<String>()));
            }
            if let Err(e) = crate::extend::extend(doc, &font, &missing, source) {
                return fail(e);
            }
            font = match Font::load(doc, &Object::Reference(fid)) {
                Some(f) => f,
                None => return fail("the font can't be read after adding letters".into()),
            };
            match font.encode(&item.text) {
                Ok(b) => {
                    warnings.push(format!("added {:?} to the font {} from your fonts", missing.iter().collect::<String>(), font.ps_name()));
                    b
                }
                Err(still) => return fail(format!("letters could not be added to the font {} (for {:?})", font.ps_name(), still.iter().collect::<String>())),
            }
        }
    };
    let size = item.size;
    let (tc, tw, th, rise) = (item.char_spacing, item.word_spacing, item.h_scale / 100.0, item.rise);
    let codes = font.codes(&encoded);
    let spaces = codes.iter().filter(|c| c.len == 1 && c.code == 32).count() as f64;
    let adv: f64 = codes.iter().map(|c| font.width(c) / 1000.0).sum();
    let width = (adv * size + tc * (codes.len() as f64 - 1.0) + tw * spaces) * th;
    let (asc, desc) = vertical(doc, fid, &font);
    let to_user = invert(&vm).unwrap_or(crate::interp::IDENTITY);
    let (ox, oy) = apply(&to_user, item.x, item.y);
    // rightwards on the shown page, in PDF space
    let (vx, vy) = (to_user[0], to_user[1]);
    let n = (vx * vx + vy * vy).sqrt();
    let (a, b) = (vx / n, vy / n);
    let tm: Matrix = [a, b, -b, a, ox, oy];
    let m = mul(&tm, &vm);
    let mut r = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for px in [0.0, width] {
        for py in [rise - desc * size, rise + asc * size] {
            let (x, y) = apply(&m, px, py);
            r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
        }
    }
    let rect = r.map(|v| (v * 1000.0).round() / 1000.0);
    let name = match resource_name(doc, page_id, fid) {
        Ok(n) => n,
        Err(e) => return fail(e),
    };
    let fill = match &item.fill {
        Some((op, vals)) if matches!(op.as_str(), "g" | "rg" | "k") => format!("{} {op}", vals.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ")),
        _ => format!("{} rg", item.color.iter().map(|v| num(*v)).collect::<Vec<_>>().join(" ")),
    };
    let ops = vec![
        Operation::new("q", vec![]),
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(name.into_bytes()), Object::Real(size)]),
        Operation::new("Tc", vec![Object::Real(tc)]),
        Operation::new("Tw", vec![Object::Real(tw)]),
        Operation::new("Tz", vec![Object::Real(th * 100.0)]),
        Operation::new("Ts", vec![Object::Real(rise)]),
        Operation::new("Tr", vec![Object::Integer(0)]),
    ];
    let mut data = Content { operations: ops }.encode().unwrap_or_default();
    data.push(b'\n');
    data.extend_from_slice(fill.as_bytes());
    data.push(b'\n');
    let tail = Content {
        operations: vec![
            Operation::new("Tm", tm.iter().map(|v| Object::Real((v * 1e5).round() / 1e5)).collect()),
            Operation::new("Tj", vec![Object::String(encoded, StringFormat::Hexadecimal)]),
            Operation::new("ET", vec![]),
            Operation::new("Q", vec![]),
        ],
    }
    .encode()
    .unwrap_or_default();
    data.extend(tail);
    let mut after_data = after;
    after_data.extend(data);
    if let Err(e) = add_streams(doc, page_id, before, after_data) {
        return fail(e);
    }
    isolated.insert(item.page, Ok((Vec::new(), Vec::new())));
    AddResult { ok: true, rect: Some(rect), warnings, error: None }
}

/// Draw each item's text on its page in a font of the document. One result
/// per item; a refused item draws nothing.
pub fn add_text(doc: &mut Document, items: &[NewText], source: &dyn FontSource) -> Vec<AddResult> {
    let index = font_index(doc);
    let mut isolated = BTreeMap::new();
    items.iter().map(|it| add_one(doc, it, &index, source, &mut isolated)).collect()
}

/// Embed a whole font file (one of the user's fonts) for new text on a page of
/// a PDF that has no font of its own to use. Composite (Identity-H) font with
/// every glyph's width and text, so any letter it has can be written.
/// Returns the new font's key.
pub fn embed_font(doc: &mut Document, page: usize, data: &[u8]) -> Result<String, String> {
    use read_fonts::{FontRef, TableProvider};
    let f = FontRef::new(data).map_err(|e| format!("this font file can't be read ({e})"))?;
    if f.glyf().is_err() {
        return Err("only TrueType font files can be embedded here".into());
    }
    if let Some(why) = crate::extend::embedding_forbidden(data) {
        return Err(why);
    }
    let names = crate::extend::font_names(data);
    let ps = names.first().cloned().unwrap_or_else(|| "UserFont".into()).replace(' ', "");
    let head = f.head().map_err(|e| e.to_string())?;
    let upem = head.units_per_em() as f64;
    let scale = 1000.0 / upem;
    let n = f.maxp().map_err(|e| e.to_string())?.num_glyphs() as u32;
    let hmtx = f.hmtx().map_err(|e| e.to_string())?;
    let mut widths = Vec::with_capacity(n as usize);
    for g in 0..n {
        let a = hmtx.advance(read_fonts::types::GlyphId::new(g)).unwrap_or(0) as f64 * scale;
        widths.push(Object::Integer(a.round() as i64));
    }
    let mut to_text = std::collections::BTreeMap::new();
    if let Ok(cmap) = f.cmap() {
        for rec in cmap.encoding_records() {
            if let Ok(st) = rec.subtable(cmap.offset_data()) {
                for (cp, g) in st.iter() {
                    if let (Some(c), true) = (char::from_u32(cp), g.to_u32() != 0) {
                        to_text.entry(g.to_u32()).or_insert_with(|| c.to_string());
                    }
                }
            }
        }
    }
    let (asc, desc) = f.hhea().map(|h| (h.ascender().to_i16() as f64 * scale, h.descender().to_i16() as f64 * scale)).unwrap_or((800.0, -200.0));
    let bbox: Vec<Object> = [head.x_min(), head.y_min(), head.x_max(), head.y_max()].iter().map(|v| Object::Integer((*v as f64 * scale).round() as i64)).collect();
    let mut ff = lopdf::Stream::new(Dictionary::new(), data.to_vec());
    ff.dict.set("Length1", Object::Integer(data.len() as i64));
    let _ = ff.compress();
    let ff_id = doc.add_object(ff);
    let mut fd = Dictionary::new();
    fd.set("Type", Object::Name(b"FontDescriptor".to_vec()));
    fd.set("FontName", Object::Name(ps.clone().into_bytes()));
    fd.set("Flags", Object::Integer(32));
    fd.set("FontBBox", Object::Array(bbox));
    fd.set("ItalicAngle", Object::Integer(0));
    fd.set("Ascent", Object::Integer(asc.round() as i64));
    fd.set("Descent", Object::Integer(desc.round() as i64));
    fd.set("CapHeight", Object::Integer((asc * 0.9).round() as i64));
    fd.set("StemV", Object::Integer(80));
    fd.set("FontFile2", Object::Reference(ff_id));
    let fd_id = doc.add_object(fd);
    let mut cid = Dictionary::new();
    cid.set("Type", Object::Name(b"Font".to_vec()));
    cid.set("Subtype", Object::Name(b"CIDFontType2".to_vec()));
    cid.set("BaseFont", Object::Name(ps.clone().into_bytes()));
    let mut info = Dictionary::new();
    info.set("Registry", Object::String(b"Adobe".to_vec(), StringFormat::Literal));
    info.set("Ordering", Object::String(b"Identity".to_vec(), StringFormat::Literal));
    info.set("Supplement", Object::Integer(0));
    cid.set("CIDSystemInfo", Object::Dictionary(info));
    cid.set("FontDescriptor", Object::Reference(fd_id));
    cid.set("CIDToGIDMap", Object::Name(b"Identity".to_vec()));
    cid.set("DW", Object::Integer(1000));
    cid.set("W", Object::Array(vec![Object::Integer(0), Object::Array(widths)]));
    let cid_id = doc.add_object(cid);
    let mut tu = lopdf::Stream::new(Dictionary::new(), crate::font::write_to_unicode(&to_text, 2));
    let _ = tu.compress();
    let tu_id = doc.add_object(tu);
    let mut t0 = Dictionary::new();
    t0.set("Type", Object::Name(b"Font".to_vec()));
    t0.set("Subtype", Object::Name(b"Type0".to_vec()));
    t0.set("BaseFont", Object::Name(ps.into_bytes()));
    t0.set("Encoding", Object::Name(b"Identity-H".to_vec()));
    t0.set("DescendantFonts", Object::Array(vec![Object::Reference(cid_id)]));
    t0.set("ToUnicode", Object::Reference(tu_id));
    let id = doc.add_object(t0);
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let pid = *pages.get(page).ok_or("no such page")?;
    resource_name(doc, pid, id)?;
    Ok(key_of(id))
}
