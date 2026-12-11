//! A PDF font as the engine needs it: codes ↔ text, widths, and which glyphs
//! the embedded program really has (an empty slot is a missing glyph).
use std::collections::{BTreeMap, HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId};
use read_fonts::{FontRef, TableProvider, types::GlyphId};

use crate::pdf::{self, get_array, get_dict, get_name, get_num};
use crate::tables;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Type1, MMType1, TrueType: one byte per code.
    Simple,
    Type3,
    /// Composite font; codes are split by the encoding CMap, glyphs found by CID.
    Type0,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramKind {
    TrueType,
    Cff,
    OpenType,
    Type1,
}

#[derive(Debug, Clone)]
pub struct Program {
    pub kind: ProgramKind,
    pub data: Vec<u8>,
    /// The stream holding it (FontFile/FontFile2/FontFile3).
    pub stream: Option<ObjectId>,
}

#[derive(Debug, Clone)]
enum Codespace {
    One,
    Two,
    CMap(Box<hayro_cmap::CMap>),
}

#[derive(Debug, Clone)]
pub struct Code {
    pub code: u32,
    /// For Type0 the CID, otherwise the code.
    pub cid: u32,
    pub pos: usize,
    pub len: usize,
}

#[derive(Debug, Clone)]
pub struct Font {
    pub kind: Kind,
    /// The font dictionary's object, when it is one (fonts are cached by it).
    pub id: Option<ObjectId>,
    /// /BaseFont as written (may carry a subset prefix).
    pub base_font: String,
    pub subset: bool,
    pub symbolic: bool,
    pub vertical: bool,
    pub program: Option<Program>,
    /// Glyph-space → text-space for Type3 (else the usual 1/1000).
    pub font_matrix: [f64; 6],
    codespace: Codespace,
    /// code → text (ToUnicode overlaid on the encoding).
    to_text: HashMap<u32, String>,
    /// codes ToUnicode declared (their glyph is looked up by byte, not by name)
    declared: HashSet<u32>,
    /// advance widths in thousandths of text space, by code (simple) or CID (Type0)
    widths: HashMap<u32, f64>,
    default_width: f64,
    /// simple fonts: glyph name of each code (from the encoding)
    names: HashMap<u32, String>,
    /// Type0: CID → GID (None: identity)
    cid_to_gid: Option<Vec<u16>>,
    /// Type3: glyph names that have a drawing procedure
    procs: HashSet<Vec<u8>>,
    /// Type3: the ones that draw something
    drawing: HashSet<Vec<u8>>,
    /// simple TrueType: code → glyph index, worked out once
    gids: HashMap<u32, u32>,
    /// bare CFF program: the glyph names it has (name-keyed) or CIDs (CID-keyed)
    cff_names: Option<HashSet<String>>,
    cff_cids: Option<HashSet<u32>>,
    standard: Option<&'static phf::Map<&'static str, f32>>,
}

pub fn strip_subset(name: &str) -> &str {
    let b = name.as_bytes();
    if b.len() > 7 && b[6] == b'+' && b[..6].iter().all(|c| c.is_ascii_uppercase()) { &name[7..] } else { name }
}

fn std14(name: &str) -> Option<(&'static phf::Map<&'static str, f32>, bool)> {
    use tables::metrics::*;
    let n = strip_subset(name).replace([' ', '-', ','], "").to_ascii_lowercase();
    // (metrics, symbolic)
    Some(match n.as_str() {
        "helvetica" | "arial" | "arialmt" => (&HELVETICA, false),
        "helveticabold" | "arialbold" | "arialboldmt" => (&HELVETICA_BOLD, false),
        "helveticaoblique" | "helveticaitalic" | "arialitalic" | "arialitalicmt" => (&HELVETICA_OBLIQUE, false),
        "helveticaboldoblique" | "helveticabolditalic" | "arialbolditalic" | "arialbolditalicmt" => {
            (&HELVETICA_BOLD_OBLIQUE, false)
        }
        "courier" | "couriernew" | "couriernewpsmt" => (&COURIER, false),
        "courierbold" | "couriernewbold" | "couriernewpsboldmt" => (&COURIER_BOLD, false),
        "courieroblique" | "courieritalic" | "couriernewitalic" => (&COURIER_OBLIQUE, false),
        "courierboldoblique" | "courierbolditalic" | "couriernewbolditalic" => (&COURIER_BOLD_OBLIQUE, false),
        "timesroman" | "times" | "timesnewroman" | "timesnewromanpsmt" => (&TIMES_ROMAN, false),
        "timesbold" | "timesnewromanbold" | "timesnewromanpsboldmt" => (&TIMES_BOLD, false),
        "timesitalic" | "timesnewromanitalic" | "timesnewromanpsitalicmt" => (&TIMES_ITALIC, false),
        "timesbolditalic" | "timesnewromanbolditalic" | "timesnewromanpsbolditalicmt" => (&TIMES_BOLD_ITALIC, false),
        "symbol" => (&SYMBOL, true),
        "zapfdingbats" => (&ZAPF_DING_BATS, true),
        _ => return None,
    })
}

/// Unicode text for a glyph name (AGL, uniXXXX, uXXXX[XX]).
pub fn glyph_name_text(name: &str) -> Option<String> {
    if let Some(s) = tables::glyph_names::get(name) {
        return Some(s.to_string());
    }
    let base = name.split('.').next().unwrap_or(name);
    if let Some(s) = tables::glyph_names::get(base) {
        return Some(s.to_string());
    }
    if let Some(hex) = base.strip_prefix("uni") {
        if hex.len() >= 4 && hex.len() % 4 == 0 {
            let mut out = String::new();
            for chunk in hex.as_bytes().chunks(4) {
                let v = u32::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
                out.push(char::from_u32(v)?);
            }
            return Some(out);
        }
    }
    if let Some(hex) = base.strip_prefix('u') {
        if (4..=6).contains(&hex.len()) {
            if let Ok(v) = u32::from_str_radix(hex, 16) {
                return char::from_u32(v).map(String::from);
            }
        }
    }
    if let Some(c) = tables::zapf_dings::glyph_name_to_unicode(base) {
        return Some(c.to_string());
    }
    None
}

// ── ToUnicode ──────────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
enum Tok {
    Hex(Vec<u8>),
    Name(String),
    Num,
    Kw(String),
    Open,
    Close,
}

fn tokens(data: &[u8]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let c = data[i];
        match c {
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'<' if data.get(i + 1) == Some(&b'<') => i += 2,
            b'>' if data.get(i + 1) == Some(&b'>') => i += 2,
            b'<' => {
                let mut hex = Vec::new();
                i += 1;
                while i < data.len() && data[i] != b'>' {
                    if data[i].is_ascii_hexdigit() {
                        hex.push(data[i]);
                    }
                    i += 1;
                }
                i += 1;
                if hex.len() % 2 == 1 {
                    hex.push(b'0');
                }
                let bytes = hex
                    .chunks(2)
                    .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap_or("00"), 16).unwrap_or(0))
                    .collect();
                out.push(Tok::Hex(bytes));
                continue;
            }
            b'[' => {
                out.push(Tok::Open);
                i += 1;
            }
            b']' => {
                out.push(Tok::Close);
                i += 1;
            }
            b'(' => {
                // literal string: skip (not used by ToUnicode in practice)
                let mut depth = 0;
                while i < data.len() {
                    match data[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                out.push(Tok::Num);
            }
            b'/' => {
                let s = i + 1;
                i += 1;
                while i < data.len() && !b" \t\r\n\x0c/[]<>(){}%".contains(&data[i]) {
                    i += 1;
                }
                out.push(Tok::Name(String::from_utf8_lossy(&data[s..i]).into_owned()));
            }
            c if c.is_ascii_whitespace() || c == 0 => i += 1,
            _ => {
                let s = i;
                while i < data.len() && !b" \t\r\n\x0c/[]<>(){}%".contains(&data[i]) {
                    i += 1;
                }
                let w = &data[s..i];
                if w.first().is_some_and(|b| b.is_ascii_digit() || *b == b'-' || *b == b'.') {
                    out.push(Tok::Num);
                } else {
                    out.push(Tok::Kw(String::from_utf8_lossy(w).into_owned()));
                }
                if i == s {
                    i += 1;
                }
            }
        }
    }
    out
}

fn be(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0u32, |a, &b| (a << 8) | b as u32)
}

fn utf16(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
    String::from_utf16_lossy(&units)
}

/// A ToUnicode CMap: code → text, and the byte length of codes.
#[derive(Debug, Default, Clone)]
pub struct ToUnicode {
    pub map: BTreeMap<u32, String>,
    pub ranges: Vec<(usize, u32, u32)>,
}

pub fn parse_to_unicode(data: &[u8]) -> ToUnicode {
    // A hostile file could ask for huge texts repeated over huge ranges: real
    // entries are a few UTF-16 units, and a font maps far fewer codes than this.
    const MAX_DST: usize = 512;
    const MAX_ENTRIES: usize = 1 << 20;
    let toks = tokens(data);
    let mut out = ToUnicode::default();
    let mut budget = MAX_ENTRIES;
    let mut i = 0;
    while i < toks.len() && budget > 0 {
        match &toks[i] {
            Tok::Kw(k) if k == "begincodespacerange" => {
                i += 1;
                while i + 1 < toks.len() {
                    match (&toks[i], &toks[i + 1]) {
                        (Tok::Hex(lo), Tok::Hex(hi)) => {
                            out.ranges.push((lo.len(), be(lo), be(hi)));
                            i += 2;
                        }
                        _ => break,
                    }
                }
            }
            Tok::Kw(k) if k == "beginbfchar" => {
                i += 1;
                while i + 1 < toks.len() {
                    match (&toks[i], &toks[i + 1]) {
                        (Tok::Hex(src), Tok::Hex(dst)) => {
                            if dst.len() <= MAX_DST && budget > 0 {
                                out.map.insert(be(src), utf16(dst));
                                budget -= 1;
                            }
                            i += 2;
                        }
                        (Tok::Hex(src), Tok::Name(n)) => {
                            if let Some(t) = glyph_name_text(n) {
                                out.map.insert(be(src), t);
                            }
                            i += 2;
                        }
                        _ => break,
                    }
                }
            }
            Tok::Kw(k) if k == "beginbfrange" => {
                i += 1;
                while i + 2 < toks.len() {
                    let (Tok::Hex(lo), Tok::Hex(hi)) = (&toks[i], &toks[i + 1]) else { break };
                    let (lo, hi) = (be(lo), be(hi));
                    if hi < lo || hi - lo > 0x10000 {
                        i += 3;
                        continue;
                    }
                    match &toks[i + 2] {
                        Tok::Hex(dst) if dst.len() > MAX_DST => i += 3,
                        Tok::Hex(dst) => {
                            let mut units: Vec<u16> = dst
                                .chunks(2)
                                .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
                                .collect();
                            for code in lo..=hi {
                                if budget == 0 {
                                    break;
                                }
                                budget -= 1;
                                out.map.insert(code, String::from_utf16_lossy(&units));
                                if let Some(last) = units.last_mut() {
                                    *last = last.wrapping_add(1);
                                }
                            }
                            i += 3;
                        }
                        Tok::Open => {
                            let mut j = i + 3;
                            let mut code = lo;
                            while j < toks.len() && toks[j] != Tok::Close {
                                if let Tok::Hex(d) = &toks[j] {
                                    if code <= hi && d.len() <= MAX_DST && budget > 0 {
                                        out.map.insert(code, utf16(d));
                                        budget -= 1;
                                    }
                                    code += 1;
                                }
                                j += 1;
                            }
                            i = j + 1;
                        }
                        _ => i += 3,
                    }
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Write a ToUnicode CMap for `map` with codes of `bytes` bytes.
pub fn write_to_unicode(map: &BTreeMap<u32, String>, bytes: usize) -> Vec<u8> {
    let hex = |v: u32| format!("{:0w$X}", v, w = bytes * 2);
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n",
    );
    s += &format!("<{}> <{}>\nendcodespacerange\n", hex(0), hex(if bytes == 1 { 0xFF } else { 0xFFFF }));
    let entries: Vec<_> = map.iter().collect();
    for chunk in entries.chunks(100) {
        s += &format!("{} beginbfchar\n", chunk.len());
        for (code, text) in chunk {
            let u: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            s += &format!("<{}> <{}>\n", hex(**code), u);
        }
        s += "endbfchar\n";
    }
    s += "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
    s.into_bytes()
}

// ── loading ────────────────────────────────────────────────────────────

fn base_encoding(name: &[u8]) -> Option<fn(u8) -> Option<&'static str>> {
    Some(match name {
        b"WinAnsiEncoding" => tables::win_ansi::get_strict,
        b"MacRomanEncoding" => tables::mac_roman::get,
        b"MacExpertEncoding" => tables::mac_expert::get,
        b"StandardEncoding" => tables::standard::get,
        _ => return None,
    })
}

impl Font {
    pub fn load(doc: &Document, obj: &Object) -> Option<Font> {
        let id = pdf::ref_id(obj);
        let d = pdf::dict(doc, obj)?;
        let subtype = get_name(doc, d, b"Subtype").unwrap_or(b"Type1");
        let base_font = get_name(doc, d, b"BaseFont").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
        let mut f = Font {
            kind: match subtype {
                b"Type0" => Kind::Type0,
                b"Type3" => Kind::Type3,
                _ => Kind::Simple,
            },
            id,
            subset: strip_subset(&base_font) != base_font,
            base_font,
            symbolic: false,
            vertical: false,
            program: None,
            font_matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
            codespace: Codespace::One,
            to_text: HashMap::new(),
            declared: HashSet::new(),
            widths: HashMap::new(),
            default_width: 0.0,
            names: HashMap::new(),
            cid_to_gid: None,
            procs: HashSet::new(),
            drawing: HashSet::new(),
            gids: HashMap::new(),
            cff_names: None,
            cff_cids: None,
            standard: None,
        };
        match f.kind {
            Kind::Type0 => f.load_type0(doc, d),
            _ => f.load_simple(doc, d),
        }
        // ToUnicode is authoritative
        if let Some(data) = d.get(b"ToUnicode").ok().and_then(|o| pdf::stream_data(doc, o)) {
            let tu = parse_to_unicode(&data);
            for (code, text) in tu.map {
                if text.chars().all(|c| c == '\0') {
                    f.to_text.remove(&code);
                    continue;
                }
                f.declared.insert(code);
                f.to_text.insert(code, text);
            }
        }
        Some(f)
    }

    fn descriptor<'a>(doc: &'a Document, d: &'a Dictionary) -> Option<&'a Dictionary> {
        get_dict(doc, d, b"FontDescriptor")
    }

    fn load_program(&mut self, doc: &Document, fd: &Dictionary) {
        for (key, kind) in [(&b"FontFile2"[..], ProgramKind::TrueType), (b"FontFile3", ProgramKind::Cff), (b"FontFile", ProgramKind::Type1)] {
            if let Ok(o) = fd.get(key) {
                if let Some(data) = pdf::stream_data(doc, o) {
                    let kind = if kind == ProgramKind::Cff {
                        match pdf::dict(doc, o).and_then(|sd| get_name(doc, sd, b"Subtype")) {
                            Some(b"OpenType") => ProgramKind::OpenType,
                            _ => ProgramKind::Cff,
                        }
                    } else {
                        kind
                    };
                    if kind == ProgramKind::Cff {
                        self.read_cff(&data);
                    }
                    self.program = Some(Program { kind, data, stream: pdf::ref_id(o) });
                    return;
                }
            }
        }
    }

    fn load_simple(&mut self, doc: &Document, d: &Dictionary) {
        let fd = Self::descriptor(doc, d);
        if let Some(fd) = fd {
            let flags = get_num(doc, fd, b"Flags").unwrap_or(0.0) as u32;
            self.symbolic = flags & 4 != 0 && flags & 32 == 0;
            self.default_width = get_num(doc, fd, b"MissingWidth").unwrap_or(0.0);
            self.load_program(doc, fd);
        }
        let std = std14(&self.base_font);
        if self.program.is_none() {
            if let Some((m, sym)) = std {
                self.standard = Some(m);
                if fd.is_none() {
                    self.symbolic = sym;
                }
            }
        }
        if self.kind == Kind::Type3 {
            if let Some(m) = get_array(doc, d, b"FontMatrix") {
                let v = pdf::nums(doc, m);
                if v.len() == 6 {
                    self.font_matrix = [v[0], v[1], v[2], v[3], v[4], v[5]];
                }
            }
            if let Some(cp) = get_dict(doc, d, b"CharProcs") {
                for (k, o) in cp.iter() {
                    let data = pdf::stream_data(doc, o).unwrap_or_default();
                    self.procs.insert(k.clone());
                    if crate::type3::draws(&data) {
                        self.drawing.insert(k.clone());
                    }
                }
            }
        }
        // encoding → glyph names
        let builtin: fn(u8) -> Option<&'static str> = if std.is_some_and(|(_, s)| s) && self.program.is_none() {
            if strip_subset(&self.base_font).to_ascii_lowercase().contains("symbol") {
                tables::symbol::get
            } else {
                tables::zapf_dings::get
            }
        } else {
            tables::standard::get
        };
        let mut base: Option<fn(u8) -> Option<&'static str>> = None;
        let mut diffs: Vec<(u32, String)> = Vec::new();
        match d.get(b"Encoding").ok().map(|o| pdf::resolve(doc, o)) {
            Some(Object::Name(n)) => base = base_encoding(n),
            Some(Object::Dictionary(ed)) => {
                if let Some(n) = get_name(doc, ed, b"BaseEncoding") {
                    base = base_encoding(n);
                }
                if let Some(arr) = get_array(doc, ed, b"Differences") {
                    let mut code = 0u32;
                    for o in arr {
                        match pdf::resolve(doc, o) {
                            Object::Integer(i) => code = *i as u32,
                            Object::Name(n) => {
                                diffs.push((code, String::from_utf8_lossy(n).into_owned()));
                                code += 1;
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        let has_encoding = base.is_some() || !diffs.is_empty();
        // symbolic TrueType without an encoding: codes are glyph positions; text comes from ToUnicode
        let base = base.unwrap_or(if self.symbolic && self.program.is_some() { |_| None } else { builtin });
        for code in 0u32..256 {
            if let Some(n) = base(code as u8) {
                self.names.insert(code, n.to_string());
            }
        }
        if !has_encoding && self.program.as_ref().is_some_and(|p| p.kind == ProgramKind::TrueType) && !self.symbolic {
            // nonsymbolic TrueType without /Encoding: StandardEncoding names; WinAnsi is what writers mean
            for code in 0u32..256 {
                if let Some(n) = tables::win_ansi::get_strict(code as u8) {
                    self.names.insert(code, n.to_string());
                }
            }
        }
        for (code, n) in diffs {
            self.names.insert(code, n);
        }
        for (code, n) in &self.names {
            if let Some(t) = glyph_name_text(n) {
                self.to_text.insert(*code, t);
            }
        }
        if self.program.as_ref().is_some_and(|p| matches!(p.kind, ProgramKind::TrueType | ProgramKind::OpenType)) {
            for code in 0u32..256 {
                if let Some(g) = self.find_simple_gid(code) {
                    self.gids.insert(code, g);
                }
            }
            if !has_encoding {
                self.text_from_program();
            }
        }
        // widths
        let first = get_num(doc, d, b"FirstChar").unwrap_or(0.0) as u32;
        if let Some(w) = get_array(doc, d, b"Widths") {
            for (i, v) in pdf::nums(doc, w).into_iter().enumerate() {
                self.widths.insert(first + i as u32, v);
            }
        } else if let Some(m) = self.standard {
            for (code, n) in &self.names {
                if let Some(w) = m.get(n.as_str()) {
                    self.widths.insert(*code, *w as f64);
                }
            }
        } else if let Some(p) = self.program.as_ref().filter(|p| matches!(p.kind, ProgramKind::TrueType | ProgramKind::OpenType)) {
            // no /Widths: the program's own advances
            if let Ok(fr) = FontRef::new(&p.data) {
                let upem = fr.head().map(|h| h.units_per_em() as f64).unwrap_or(1000.0);
                if let Ok(hmtx) = fr.hmtx() {
                    for code in 0u32..256 {
                        if let Some(g) = self.simple_gid(code) {
                            if let Some(a) = hmtx.advance(GlyphId::new(g)) {
                                self.widths.insert(code, a as f64 * 1000.0 / upem);
                            }
                        }
                    }
                }
            }
        }
    }

    fn load_type0(&mut self, doc: &Document, d: &Dictionary) {
        self.codespace = match d.get(b"Encoding").ok().map(|o| pdf::resolve(doc, o)) {
            Some(Object::Name(n)) if n == b"Identity-H" => Codespace::Two,
            Some(Object::Name(n)) if n == b"Identity-V" => {
                self.vertical = true;
                Codespace::Two
            }
            Some(Object::Name(n)) => {
                let cm = hayro_cmap::load_embedded(hayro_cmap::CMapName::from_bytes(n))
                    .and_then(|data| hayro_cmap::CMap::parse(data, |name| hayro_cmap::load_embedded(name)));
                if let Some(cm) = cm {
                    self.vertical = matches!(cm.metadata().writing_mode, Some(hayro_cmap::WritingMode::Vertical));
                    Codespace::CMap(Box::new(cm))
                } else {
                    Codespace::Two
                }
            }
            Some(Object::Stream(s)) => {
                let data = crate::pdf::decoded(s);
                match hayro_cmap::CMap::parse(&data, |name| hayro_cmap::load_embedded(name)) {
                    Some(cm) => {
                        self.vertical = matches!(cm.metadata().writing_mode, Some(hayro_cmap::WritingMode::Vertical));
                        Codespace::CMap(Box::new(cm))
                    }
                    None => Codespace::Two,
                }
            }
            _ => Codespace::Two,
        };
        let Some(desc) = get_array(doc, d, b"DescendantFonts").and_then(|a| a.first()).and_then(|o| pdf::dict(doc, o)) else {
            return;
        };
        if let Some(fd) = Self::descriptor(doc, desc) {
            self.load_program(doc, fd);
        }
        self.default_width = get_num(doc, desc, b"DW").unwrap_or(1000.0);
        if let Some(w) = get_array(doc, desc, b"W") {
            let mut i = 0;
            while i < w.len() {
                let Some(start) = pdf::num(pdf::resolve(doc, &w[i])) else { break };
                match w.get(i + 1).map(|o| pdf::resolve(doc, o)) {
                    Some(Object::Array(list)) => {
                        for (k, v) in pdf::nums(doc, list).into_iter().enumerate() {
                            self.widths.insert(start as u32 + k as u32, v);
                        }
                        i += 2;
                    }
                    Some(o) => {
                        let end = pdf::num(o).unwrap_or(start);
                        let v = w.get(i + 2).and_then(|o| pdf::num(pdf::resolve(doc, o))).unwrap_or(self.default_width);
                        if end >= start && end - start <= 65536.0 {
                            for c in start as u32..=end as u32 {
                                self.widths.insert(c, v);
                            }
                        }
                        i += 3;
                    }
                    None => break,
                }
            }
        }
        if let Some(Object::Stream(s)) = desc.get(b"CIDToGIDMap").ok().map(|o| pdf::resolve(doc, o)) {
            let data = crate::pdf::decoded(s);
            self.cid_to_gid = Some(data.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect());
        }
    }

    /// Which glyphs a bare CFF program has.
    fn read_cff(&mut self, data: &[u8]) {
        use read_fonts::ps::cff::CffFontRef;
        let Ok(cff) = CffFontRef::new_cff(data, 0, None) else { return };
        let Some(charset) = cff.charset() else { return };
        let n = cff.num_glyphs();
        if cff.is_cid() {
            let cids = (0..n).filter_map(|g| charset.string_id(GlyphId::new(g)).map(|s| s.to_u16() as u32)).collect();
            self.cff_cids = Some(cids);
        } else {
            let names = (1..n)
                .filter_map(|g| charset.string_id(GlyphId::new(g)))
                .filter_map(|sid| cff.string(sid))
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .collect();
            self.cff_names = Some(names);
        }
    }

    // ── reading text ──────────────────────────────────────────────────

    pub fn code_bytes(&self) -> usize {
        match &self.codespace {
            Codespace::One => 1,
            Codespace::Two => 2,
            Codespace::CMap(_) => 0,
        }
    }

    /// Split a shown string into codes.
    pub fn codes(&self, bytes: &[u8]) -> Vec<Code> {
        let mut out = Vec::new();
        match &self.codespace {
            Codespace::One => {
                for (i, &b) in bytes.iter().enumerate() {
                    out.push(Code { code: b as u32, cid: b as u32, pos: i, len: 1 });
                }
            }
            Codespace::Two => {
                for (i, c) in bytes.chunks(2).enumerate() {
                    let v = be(c);
                    out.push(Code { code: v, cid: v, pos: i * 2, len: c.len() });
                }
            }
            Codespace::CMap(cm) => {
                let ranges = cm.codespace_ranges();
                let mut i = 0;
                while i < bytes.len() {
                    let mut len = 0;
                    for n in 1..=4usize {
                        if i + n > bytes.len() {
                            break;
                        }
                        let v = be(&bytes[i..i + n]);
                        if ranges.iter().any(|r| r.byte_len() as usize == n && r.low() <= v && v <= r.high()) {
                            len = n;
                            break;
                        }
                    }
                    let len = if len == 0 { ranges.first().map(|r| r.byte_len() as usize).unwrap_or(1).min(bytes.len() - i) } else { len };
                    let v = be(&bytes[i..i + len]);
                    let cid = cm.lookup_cid_code(v, len as u8).unwrap_or(0);
                    out.push(Code { code: v, cid, pos: i, len });
                    i += len;
                }
            }
        }
        out
    }

    /// Text of one code (U+FFFD when the PDF doesn't say).
    pub fn text(&self, code: u32) -> String {
        self.to_text.get(&code).cloned().unwrap_or_else(|| "\u{FFFD}".to_string())
    }

    /// Advance in thousandths of text space (Type3: via its FontMatrix).
    pub fn width(&self, c: &Code) -> f64 {
        let key = if self.kind == Kind::Type0 { c.cid } else { c.code };
        let w = self.widths.get(&key).copied().unwrap_or(self.default_width);
        if self.kind == Kind::Type3 { w * self.font_matrix[0] * 1000.0 } else { w }
    }

    pub fn width_of(&self, code: u32) -> f64 {
        let cid = match &self.codespace {
            Codespace::CMap(cm) => cm.lookup_cid_code(code, self.cmap_len(code)).unwrap_or(0),
            _ => code,
        };
        self.width(&Code { code, cid, pos: 0, len: 0 })
    }

    fn cmap_len(&self, code: u32) -> u8 {
        if let Codespace::CMap(cm) = &self.codespace {
            for r in cm.codespace_ranges() {
                if r.low() <= code && code <= r.high() {
                    return r.byte_len();
                }
            }
        }
        2
    }

    pub fn ps_name(&self) -> &str {
        strip_subset(&self.base_font)
    }

    // ── glyph presence ────────────────────────────────────────────────

    fn simple_gid(&self, code: u32) -> Option<u32> {
        self.gids.get(&code).copied()
    }

    /// Codes with no text yet read it from the program: glyph name in 'post',
    /// else the Unicode cmap entry that leads to the same glyph.
    fn text_from_program(&mut self) {
        let Some(p) = self.program.as_ref() else { return };
        let Ok(fr) = FontRef::new(&p.data) else { return };
        let post = fr.post().ok();
        let mut reverse: HashMap<u32, char> = HashMap::new();
        if let Ok(cmap) = fr.cmap() {
            for rec in cmap.encoding_records() {
                let pid = rec.platform_id() as u16;
                if !(pid == 0 || (pid == 3 && matches!(rec.encoding_id(), 1 | 10))) {
                    continue;
                }
                if let Ok(st) = rec.subtable(cmap.offset_data()) {
                    for (cp, g) in st.iter() {
                        if let Some(c) = char::from_u32(cp) {
                            reverse.entry(g.to_u32()).or_insert(c);
                        }
                    }
                }
            }
        }
        for (code, gid) in self.gids.clone() {
            if self.to_text.contains_key(&code) {
                continue;
            }
            let by_name = post
                .as_ref()
                .and_then(|p| p.glyph_name(read_fonts::types::GlyphId16::new(gid as u16)))
                .filter(|n| *n != ".notdef")
                .and_then(glyph_name_text);
            // nothing names a control code: the same font on this device, glyph for glyph
            let by_shape = || {
                char::from_u32(code).filter(|c| c.is_control())?;
                crate::refs::find(&self.base_font).iter().find_map(|src| crate::fontext::char_with_outline(&p.data, gid, src)).map(|c| c.to_string())
            };
            // nothing says: the code is the character (what MuPDF and most viewers do)
            let t = by_name
                .or_else(|| reverse.get(&gid).map(|c| c.to_string()))
                .or_else(by_shape)
                .or_else(|| char::from_u32(code).map(|c| c.to_string()));
            if let Some(t) = t {
                self.to_text.insert(code, t);
            }
        }
    }

    fn find_simple_gid(&self, code: u32) -> Option<u32> {
        let p = self.program.as_ref()?;
        let fr = FontRef::new(&p.data).ok()?;
        let cmap = fr.cmap().ok()?;
        let mut by: HashMap<(u16, u16), read_fonts::tables::cmap::CmapSubtable> = HashMap::new();
        for rec in cmap.encoding_records() {
            if let Ok(st) = rec.subtable(cmap.offset_data()) {
                by.entry((rec.platform_id() as u16, rec.encoding_id())).or_insert(st);
            }
        }
        let nonzero = |g: Option<GlyphId>| g.map(|g| g.to_u32()).filter(|&g| g != 0);
        if let Some(st) = by.get(&(3, 0)) {
            for off in [0xF000u32, 0xF100, 0xF200, 0] {
                if let Some(g) = nonzero(st.map_codepoint(off + code)) {
                    return Some(g);
                }
            }
        }
        if !self.symbolic || self.declared.contains(&code) || !by.contains_key(&(3, 0)) {
            if let Some(st) = by.get(&(3, 1)) {
                if let Some(t) = self.names.get(&code).and_then(|n| glyph_name_text(n)) {
                    if let Some(c) = t.chars().next() {
                        if let Some(g) = nonzero(st.map_codepoint(c as u32)) {
                            return Some(g);
                        }
                    }
                }
            }
            if let Some(st) = by.get(&(1, 0)) {
                let mac = self.names.get(&code).and_then(|n| tables::mac_roman::get_inverse(n)).map(|b| b as u32).unwrap_or(code);
                if let Some(g) = nonzero(st.map_codepoint(mac)) {
                    return Some(g);
                }
                if let Some(g) = nonzero(st.map_codepoint(code)) {
                    return Some(g);
                }
            }
        }
        // by name through 'post'
        let name = self.names.get(&code)?;
        let post = fr.post().ok()?;
        let n = fr.maxp().ok()?.num_glyphs() as u32;
        (1..n).find(|&g| post.glyph_name(read_fonts::types::GlyphId16::new(g as u16)) == Some(name.as_str()))
    }

    /// The glyph index drawn for code `c`, when the program can be read.
    pub fn gid(&self, c: &Code) -> Option<u32> {
        match self.kind {
            Kind::Type0 => {
                let p = self.program.as_ref()?;
                if !matches!(p.kind, ProgramKind::TrueType | ProgramKind::OpenType) {
                    return None;
                }
                match &self.cid_to_gid {
                    Some(map) => map.get(c.cid as usize).map(|&g| g as u32),
                    None => Some(c.cid),
                }
            }
            Kind::Simple => {
                let p = self.program.as_ref()?;
                if matches!(p.kind, ProgramKind::TrueType | ProgramKind::OpenType) { self.simple_gid(c.code) } else { None }
            }
            Kind::Type3 => None,
        }
    }

    /// Whether code `c` draws something (whitespace counts if the slot exists).
    /// `None`: can't tell (program not readable) — assume it does.
    pub fn has_glyph(&self, c: &Code, text: &str) -> Option<bool> {
        let blank = !text.is_empty() && text.chars().all(char::is_whitespace);
        match self.kind {
            Kind::Type3 => {
                let n = self.names.get(&c.code)?;
                Some(if blank { self.procs.contains(n.as_bytes()) } else { self.drawing.contains(n.as_bytes()) })
            }
            _ if self.program.is_none() => {
                // not embedded: the viewer supplies the font; standard fonts must know the glyph
                match (self.standard, self.names.get(&c.code)) {
                    (Some(m), Some(n)) => Some(m.contains_key(n.as_str())),
                    (Some(_), None) => Some(false),
                    _ => None,
                }
            }
            _ => {
                let p = self.program.as_ref()?;
                if p.kind == ProgramKind::Cff {
                    if let Some(names) = &self.cff_names {
                        let n = self.names.get(&c.code)?;
                        return Some(names.contains(n));
                    }
                    if let Some(cids) = &self.cff_cids {
                        return Some(cids.contains(&c.cid) && c.cid != 0);
                    }
                    return None;
                }
                if !matches!(p.kind, ProgramKind::TrueType | ProgramKind::OpenType) {
                    return None;
                }
                let fr = FontRef::new(&p.data).ok()?;
                let Some(gid) = self.gid(c) else { return Some(false) };
                if gid == 0 && !blank {
                    return Some(false);
                }
                let n = fr.maxp().ok()?.num_glyphs() as u32;
                if gid >= n {
                    return Some(false);
                }
                if blank {
                    return Some(true);
                }
                if let (Ok(loca), Ok(glyf)) = (fr.loca(None), fr.glyf()) {
                    return Some(matches!(loca.get_glyf(GlyphId::new(gid), &glyf), Ok(Some(_))));
                }
                // CFF-flavoured OpenType: trust it
                None
            }
        }
    }

    /// Codes that would draw `ch`, best first (declared by ToUnicode, then by encoding).
    pub fn codes_for(&self, ch: &str) -> Vec<u32> {
        let mut v: Vec<u32> = self.to_text.iter().filter(|(_, t)| t.as_str() == ch).map(|(c, _)| *c).collect();
        v.sort_by_key(|c| (!self.declared.contains(c), *c));
        v
    }

    /// Encode `text`; Err(missing characters) when some can't be drawn.
    pub fn encode(&self, text: &str) -> Result<Vec<u8>, Vec<char>> {
        let mut out = Vec::new();
        let mut missing = Vec::new();
        for ch in text.chars() {
            let s = ch.to_string();
            let found = self.codes_for(&s).into_iter().find(|&code| {
                let c = self.code_of(code);
                self.has_glyph(&c, &s).unwrap_or(true)
            });
            match found {
                Some(code) => out.extend(self.code_to_bytes(code)),
                None => {
                    if !missing.contains(&ch) {
                        missing.push(ch);
                    }
                }
            }
        }
        if missing.is_empty() { Ok(out) } else { Err(missing) }
    }

    pub fn code_of(&self, code: u32) -> Code {
        let len = match &self.codespace {
            Codespace::One => 1,
            Codespace::Two => 2,
            Codespace::CMap(_) => self.cmap_len(code) as usize,
        };
        let cid = match &self.codespace {
            Codespace::CMap(cm) => cm.lookup_cid_code(code, len as u8).unwrap_or(0),
            _ => code,
        };
        Code { code, cid, pos: 0, len }
    }

    pub fn code_to_bytes(&self, code: u32) -> Vec<u8> {
        let len = self.code_of(code).len;
        (0..len).rev().map(|k| (code >> (8 * k)) as u8).collect()
    }

    /// The whole code → text map (for rewriting ToUnicode).
    pub fn text_map(&self) -> BTreeMap<u32, String> {
        self.to_text.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    pub fn glyph_name(&self, code: u32) -> Option<&str> {
        self.names.get(&code).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_unicode_ignores_hostile_sizes() {
        // a 2 KB text over a 65,536-code range, many times over: skipped, not 8 GB
        let big = "41".repeat(1024);
        let mut cm = String::from("1 beginbfrange ");
        for n in 0..64u32 {
            cm += &format!("<{:04X}0000> <{:04X}FFFF> <{big}> ", n, n);
        }
        cm += "endbfrange 1 beginbfchar <01> <0041> endbfchar 1 beginbfrange <0000> <FFFF> <0042> endbfrange";
        let t = parse_to_unicode(cm.as_bytes());
        assert_eq!(t.map.get(&0).map(String::as_str), Some("B")); // the normal entries after them still count
        assert_eq!(t.map.get(&1).map(String::as_str), Some("C"));
        assert!(t.map.len() <= 1 << 20);
    }

    #[test]
    fn to_unicode_ranges_and_chars() {
        let cm = b"1 begincodespacerange <00> <FF> endcodespacerange 2 beginbfchar <01> <00B7> <02> <D83DDE00> endbfchar \
                   1 beginbfrange <41> <43> <0061> endbfrange 1 beginbfrange <50> <51> [<0078> <00790301>] endbfrange";
        let t = parse_to_unicode(cm);
        assert_eq!(t.map[&1], "·");
        assert_eq!(t.map[&2], "😀");
        assert_eq!(t.map[&0x43], "c");
        assert_eq!(t.map[&0x51], "y\u{301}");
        let back = parse_to_unicode(&write_to_unicode(&t.map, 1));
        assert_eq!(back.map, t.map);
    }

    #[test]
    fn glyph_names() {
        assert_eq!(glyph_name_text("A").as_deref(), Some("A"));
        assert_eq!(glyph_name_text("uni20AC").as_deref(), Some("€"));
        assert_eq!(glyph_name_text("u1F600").as_deref(), Some("😀"));
        assert_eq!(glyph_name_text("f_i").as_deref(), None);
        assert_eq!(strip_subset("ABCDEF+Arial"), "Arial");
        assert_eq!(strip_subset("Arial"), "Arial");
    }
}
