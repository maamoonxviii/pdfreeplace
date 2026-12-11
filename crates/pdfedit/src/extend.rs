//! Adding missing letters to a font embedded in the PDF, from the very same
//! font on this device (never a look-alike: names and outlines must agree).
use std::collections::{BTreeMap, HashMap};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use read_fonts::{FontRef, TableProvider};

use crate::font::{Font, Kind, ProgramKind, write_to_unicode};
use crate::fontext;
use crate::pdf;
use crate::replace::FontSource;

/// Lowercase, without spaces, hyphens, underscores or commas, and without a
/// trailing "Regular" ("Liberation Serif Regular" = "LiberationSerif").
pub fn norm_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| !matches!(c, ' ' | '-' | '_' | ',')).flat_map(char::to_lowercase).collect();
    match n.strip_suffix("regular") {
        Some(b) if !b.is_empty() => b.to_string(),
        _ => n,
    }
}

/// PostScript and full names of a font file.
pub fn font_names(data: &[u8]) -> Vec<String> {
    let Ok(f) = FontRef::new(data) else { return Vec::new() };
    let Ok(name) = f.name() else { return Vec::new() };
    let mut out = Vec::new();
    for rec in name.name_record() {
        let id = rec.name_id().to_u16();
        if id == 6 || id == 4 {
            if let Ok(s) = rec.string(name.string_data()) {
                let s: String = s.chars().collect();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

/// Why a font file may not be put into a PDF, when its maker forbade it (the
/// "restricted licence" embedding flag in its OS/2 table).
pub fn embedding_forbidden(data: &[u8]) -> Option<String> {
    let f = FontRef::new(data).ok()?;
    let os2 = f.os2().ok()?;
    // bit 1 alone: no embedding at all (with other bits set, the least restrictive applies)
    (os2.fs_type() & 0x000E == 0x0002).then(|| {
        let name = font_names(data).into_iter().next().unwrap_or_else(|| "this font".into());
        format!("the maker of {name} doesn't allow it to be put into documents, so it can't be used here")
    })
}

/// Fonts held in memory (the browser's font library).
#[derive(Default)]
pub struct MemFonts {
    pub fonts: Vec<(Vec<String>, std::sync::Arc<Vec<u8>>)>,
}

impl MemFonts {
    pub fn add(&mut self, data: Vec<u8>) -> Vec<String> {
        let names = font_names(&data);
        if !names.is_empty() {
            let data = std::sync::Arc::new(data);
            crate::refs::add(names.clone(), data.clone());
            self.fonts.push((names.clone(), data));
        }
        names
    }
}

impl FontSource for MemFonts {
    fn find(&self, name: &str) -> Option<Vec<u8>> {
        let want = norm_name(name);
        self.fonts.iter().find(|(names, _)| names.iter().any(|n| norm_name(n) == want)).map(|(_, d)| d.to_vec())
    }
}

/// Font files in folders (native use: tests, the command line).
#[cfg(not(target_arch = "wasm32"))]
pub struct DirFonts {
    index: std::cell::OnceCell<Vec<(Vec<String>, std::path::PathBuf)>>,
    dirs: Vec<std::path::PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DirFonts {
    pub fn new(dirs: Vec<std::path::PathBuf>) -> Self {
        Self { index: std::cell::OnceCell::new(), dirs }
    }

    fn index(&self) -> &Vec<(Vec<String>, std::path::PathBuf)> {
        self.index.get_or_init(|| {
            let mut out = Vec::new();
            let mut stack = self.dirs.clone();
            while let Some(d) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ttf") || x.eq_ignore_ascii_case("otf")) {
                        if let Ok(data) = std::fs::read(&p) {
                            out.push((font_names(&data), p));
                        }
                    }
                }
            }
            out
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl FontSource for DirFonts {
    fn find(&self, name: &str) -> Option<Vec<u8>> {
        let want = norm_name(name);
        let (_, p) = self.index().iter().find(|(names, _)| names.iter().any(|n| norm_name(n) == want))?;
        std::fs::read(p).ok()
    }
}

fn set_font_file(doc: &mut Document, stream: ObjectId, data: Vec<u8>) -> Result<(), String> {
    match doc.get_object_mut(stream) {
        Ok(Object::Stream(s)) => {
            s.dict.remove(b"DecodeParms");
            s.dict.set("Length1", Object::Integer(data.len() as i64));
            s.set_plain_content(data);
            let _ = s.compress();
            Ok(())
        }
        _ => Err("the embedded font is gone".into()),
    }
}

fn set_to_unicode(doc: &mut Document, font_id: ObjectId, map: &BTreeMap<u32, String>, bytes: usize) -> Result<(), String> {
    let mut s = Stream::new(Dictionary::new(), write_to_unicode(map, bytes));
    let _ = s.compress();
    let sid = doc.add_object(s);
    let fd = doc.get_dictionary_mut(font_id).map_err(|e| e.to_string())?;
    fd.set("ToUnicode", Object::Reference(sid));
    Ok(())
}

/// Add `missing` letters to `font` (whose dictionary is `font.id`).
pub fn extend(doc: &mut Document, font: &Font, missing: &[char], source: &dyn FontSource) -> Result<(), String> {
    if font.kind == Kind::Type3 {
        return crate::type3::extend(doc, font, missing, source);
    }
    let name = font.ps_name().to_string();
    let Some(font_id) = font.id else { return Err(format!("letters can't be added to the font {name} (it is written inline)")) };
    let prog = font.program.as_ref().ok_or(format!("the font {name} isn't embedded, so letters can't be added to it"))?;
    if prog.kind != ProgramKind::TrueType {
        return Err(format!("letters can only be added to TrueType fonts for now ({name} is not one)"));
    }
    let stream = prog.stream.ok_or(format!("the font {name} is written inline"))?;
    let full = source.find(&name).ok_or(format!("needs the font {name}, which is not on this device"))?;
    if let Some(why) = embedding_forbidden(&full) {
        return Err(why);
    }
    // proof: letters the PDF already has are drawn exactly like the font file's
    let mut pairs = Vec::new();
    for (code, text) in font.text_map() {
        let mut cs = text.chars();
        let (Some(ch), None) = (cs.next(), cs.next()) else { continue };
        if ch.is_whitespace() {
            continue;
        }
        let c = font.code_of(code);
        if let (Some(g), Some(sg)) = (font.gid(&c), fontext::gid_for_char(&full, ch)) {
            if fontext::has_outline(&prog.data, g) {
                pairs.push((g, sg));
            }
        }
    }
    if !fontext::same_outlines(&prog.data, &full, &pairs) {
        return Err(format!("the font {name} on this device isn't the one this PDF was made with (its letters differ)"));
    }
    match font.kind {
        Kind::Simple => extend_simple(doc, font, font_id, stream, &prog.data, &full, missing),
        Kind::Type0 => extend_cid(doc, font, font_id, stream, &prog.data, &full, missing),
        Kind::Type3 => Err("Type3 letters are added elsewhere".into()),
    }
}

fn extend_simple(doc: &mut Document, font: &Font, font_id: ObjectId, stream: ObjectId, data: &[u8], full: &[u8], missing: &[char]) -> Result<(), String> {
    let map = font.text_map();
    let used: std::collections::HashSet<u32> = map.keys().copied().collect();
    // a code per letter: its own code when the encoding already means it and the slot is empty, else a free one
    let mut codes: HashMap<char, u32> = HashMap::new();
    let mut taken = used.clone();
    for &ch in missing {
        let own = map.iter().find(|(c, t)| t.as_str() == ch.to_string() && font.has_glyph(&font.code_of(**c), t) == Some(false)).map(|(c, _)| *c);
        let code = own.or_else(|| (33u32..256).chain(1..33).find(|c| !taken.contains(c)));
        let Some(code) = code else { return Err(format!("the font {} has no free codes left", font.ps_name())) };
        taken.insert(code);
        codes.insert(ch, code);
    }
    let symbolic_cmap = FontRef::new(data).ok().map(|f| fontext::cmap_mappings(&f).contains_key(&(3, 0))).unwrap_or(font.symbolic);
    let grown = fontext::add_glyphs(data, full, missing, |added| {
        let mut out = Vec::new();
        for (ch, (gid, _)) in added {
            let code = codes[ch];
            if symbolic_cmap || font.symbolic {
                out.push(((3, 0), 0xF000 + code, *gid));
            }
            if !font.symbolic {
                out.push(((3, 1), *ch as u32, *gid));
                out.push(((0, 3), *ch as u32, *gid));
            }
            out.push(((1, 0), code, *gid));
        }
        out
    })?;
    set_font_file(doc, stream, grown.font)?;
    // widths, encoding, ToUnicode
    let fd = doc.get_dictionary(font_id).map_err(|e| e.to_string())?.clone();
    let first = pdf::get_num(doc, &fd, b"FirstChar").unwrap_or(0.0) as u32;
    let mut widths: Vec<f64> = pdf::get_array(doc, &fd, b"Widths").map(|w| pdf::nums(doc, w)).unwrap_or_default();
    let mut first_char = first;
    // new widths follow the font's own convention (whole numbers when all are)
    let whole = !widths.is_empty() && widths.iter().all(|w| w.fract() == 0.0);
    for (&ch, &code) in &codes {
        let adv = grown.added[&ch].1 as f64 * 1000.0 / grown.units_per_em as f64;
        let adv = if whole { adv.round() } else { adv };
        if widths.is_empty() {
            first_char = code;
        }
        if code < first_char {
            let pad = (first_char - code) as usize;
            let mut v = vec![0.0; pad];
            v.extend(widths);
            widths = v;
            first_char = code;
        }
        let i = (code - first_char) as usize;
        if widths.len() <= i {
            widths.resize(i + 1, 0.0);
        }
        widths[i] = (adv * 1000.0).round() / 1000.0;
    }
    // a font without ToUnicode keeps being read as before: only the new codes are declared
    let had_tounicode = fd.has(b"ToUnicode");
    let mut new_map = if had_tounicode { map.clone() } else { BTreeMap::new() };
    for (&ch, &code) in &codes {
        new_map.insert(code, ch.to_string());
    }
    // a name for each new code, so viewers going by names find the letter too
    let enc = fd.get(b"Encoding").ok().cloned();
    let mut diffs: Vec<Object> = Vec::new();
    for (&ch, &code) in &codes {
        if font.glyph_name(code).and_then(crate::font::glyph_name_text).as_deref() != Some(&ch.to_string()) {
            diffs.push(Object::Integer(code as i64));
            diffs.push(Object::Name(format!("uni{:04X}", ch as u32).into_bytes()));
        }
    }
    let fdm = doc.get_dictionary_mut(font_id).map_err(|e| e.to_string())?;
    fdm.set("FirstChar", Object::Integer(first_char as i64));
    fdm.set("LastChar", Object::Integer((first_char as usize + widths.len() - 1) as i64));
    fdm.set("Widths", Object::Array(widths.into_iter().map(Object::Real).collect()));
    if enc.is_some() && !diffs.is_empty() {
        let mut ed = match enc.as_ref().map(|e| pdf::resolve(doc, e)) {
            Some(Object::Dictionary(d)) => d.clone(),
            Some(Object::Name(n)) => {
                let mut d = Dictionary::new();
                d.set("BaseEncoding", Object::Name(n.clone()));
                d
            }
            _ => Dictionary::new(),
        };
        let mut arr = match ed.get(b"Differences") {
            Ok(Object::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        arr.extend(diffs);
        ed.set("Differences", Object::Array(arr));
        ed.set("Type", Object::Name(b"Encoding".to_vec()));
        doc.get_dictionary_mut(font_id).map_err(|e| e.to_string())?.set("Encoding", Object::Dictionary(ed));
    }
    set_to_unicode(doc, font_id, &new_map, 1)
}

fn extend_cid(doc: &mut Document, font: &Font, font_id: ObjectId, stream: ObjectId, data: &[u8], full: &[u8], missing: &[char]) -> Result<(), String> {
    if font.code_bytes() != 2 {
        return Err(format!("letters can't be added to the font {} (its encoding isn't Identity)", font.ps_name()));
    }
    let fd = doc.get_dictionary(font_id).map_err(|e| e.to_string())?.clone();
    let desc_ref = pdf::get_array(doc, &fd, b"DescendantFonts").and_then(|a| a.first()).and_then(pdf::ref_id).ok_or("damaged font")?;
    let desc = doc.get_dictionary(desc_ref).map_err(|e| e.to_string())?.clone();
    let map_stream = match desc.get(b"CIDToGIDMap") {
        Ok(Object::Reference(r)) => Some(*r),
        _ => None,
    };
    let n_old = fontext::num_glyphs(data);
    let grown = fontext::add_glyphs(data, full, missing, |_| Vec::new())?;
    // CIDs: identity → CID = new gid; with a map → append to it
    let mut cids: HashMap<char, u32> = HashMap::new();
    let mut gid_map: Option<Vec<u16>> = None;
    if let Some(ms) = map_stream {
        let raw = pdf::stream_data(doc, &Object::Reference(ms)).unwrap_or_default();
        let mut m: Vec<u16> = raw.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        for &ch in missing {
            cids.insert(ch, m.len() as u32);
            m.push(grown.added[&ch].0 as u16);
        }
        gid_map = Some(m);
    } else {
        for &ch in missing {
            cids.insert(ch, grown.added[&ch].0);
        }
    }
    if cids.values().any(|&c| c > 0xFFFF) || grown.added.values().any(|&(g, _)| g > 0xFFFF) {
        return Err("the font is too large to grow".into());
    }
    let _ = n_old;
    set_font_file(doc, stream, grown.font)?;
    if let (Some(ms), Some(m)) = (map_stream, gid_map) {
        if let Ok(Object::Stream(s)) = doc.get_object_mut(ms) {
            s.dict.remove(b"DecodeParms");
            s.set_plain_content(m.iter().flat_map(|g| g.to_be_bytes()).collect());
            let _ = s.compress();
        }
    }
    // widths
    let mut w = pdf::get_array(doc, &desc, b"W").cloned().unwrap_or_default();
    let whole = w.iter().all(|o| match pdf::resolve(doc, o) {
        Object::Array(a) => pdf::nums(doc, a).iter().all(|v| v.fract() == 0.0),
        o => pdf::num(o).is_none_or(|v| v.fract() == 0.0),
    });
    for (&ch, &cid) in &cids {
        let adv = grown.added[&ch].1 as f64 * 1000.0 / grown.units_per_em as f64;
        let adv = if whole { adv.round() } else { adv };
        w.push(Object::Integer(cid as i64));
        w.push(Object::Array(vec![Object::Real((adv * 1000.0).round() / 1000.0)]));
    }
    doc.get_dictionary_mut(desc_ref).map_err(|e| e.to_string())?.set("W", Object::Array(w));
    let mut map = if fd.has(b"ToUnicode") { font.text_map() } else { BTreeMap::new() };
    for (&ch, &cid) in &cids {
        map.insert(cid, ch.to_string());
    }
    set_to_unicode(doc, font_id, &map, 2)
}
