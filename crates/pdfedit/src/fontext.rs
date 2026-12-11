//! Adding glyphs to an embedded TrueType subset, copied from the full font it
//! was made from (the same font, proven by comparing outlines first).
use std::collections::{BTreeMap, HashMap};

use read_fonts::types::{GlyphId, Tag};
use read_fonts::{FontRef, TableProvider};
use write_fonts::FontBuilder;

/// Big-endian u16 at `o`; 0 past the end (embedded fonts are often cut short).
fn u16_at(d: &[u8], o: usize) -> u16 {
    match d.get(o..o + 2) {
        Some(b) => u16::from_be_bytes([b[0], b[1]]),
        None => 0,
    }
}

/// First two bytes as a signed number (a glyph's contour count); 0 when missing.
fn i16_head(d: &[u8]) -> i16 {
    u16_at(d, 0) as i16
}

fn table<'a>(f: &FontRef<'a>, tag: &[u8; 4]) -> Option<&'a [u8]> {
    f.table_data(Tag::new(tag)).map(|d| d.as_bytes())
}

/// Byte ranges of every glyph in 'glyf'.
fn glyph_ranges(f: &FontRef) -> Result<Vec<(usize, usize)>, String> {
    let head = table(f, b"head").ok_or("no head table")?;
    let long = u16_at(head, 50) != 0;
    let loca = table(f, b"loca").ok_or("no loca table")?;
    let n = f.maxp().map_err(|e| e.to_string())?.num_glyphs() as usize;
    let need = if long { (n + 1) * 4 } else { (n + 1) * 2 };
    if head.len() < 52 || loca.len() < need {
        return Err("damaged loca table".into());
    }
    let off = |i: usize| -> usize {
        if long {
            u32::from_be_bytes([loca[i * 4], loca[i * 4 + 1], loca[i * 4 + 2], loca[i * 4 + 3]]) as usize
        } else {
            u16_at(loca, i * 2) as usize * 2
        }
    };
    // every range lies inside 'glyf' (a glyph running past it is empty)
    let glyf_len = table(f, b"glyf").map(|g| g.len()).unwrap_or(0);
    Ok((0..n)
        .map(|i| {
            let (s, e) = (off(i), off(i + 1));
            if s <= e && e <= glyf_len { (s, e) } else { (0, 0) }
        })
        .collect())
}

/// Components a composite glyph uses: (byte offset of its glyph index, gid).
fn components(g: &[u8]) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    if g.len() < 10 || i16_head(g) >= 0 {
        return out;
    }
    let mut p = 10;
    loop {
        if p + 4 > g.len() {
            break;
        }
        let flags = u16_at(g, p);
        out.push((p + 2, u16_at(g, p + 2)));
        p += 4;
        p += if flags & 0x0001 != 0 { 4 } else { 2 };
        if flags & 0x0008 != 0 {
            p += 2;
        } else if flags & 0x0040 != 0 {
            p += 4;
        } else if flags & 0x0080 != 0 {
            p += 8;
        }
        if flags & 0x0020 == 0 {
            break;
        }
    }
    out
}

fn h_metric(f: &FontRef, gid: u32) -> (u16, i16) {
    let hmtx = table(f, b"hmtx").unwrap_or(&[]);
    let nh = table(f, b"hhea").map(|h| u16_at(h, 34) as usize).unwrap_or(0).max(1);
    let g = gid as usize;
    if g < nh {
        if hmtx.len() >= g * 4 + 4 {
            return (u16_at(hmtx, g * 4), u16_at(hmtx, g * 4 + 2) as i16);
        }
    } else {
        let adv = if hmtx.len() >= nh * 4 { u16_at(hmtx, (nh - 1) * 4) } else { 0 };
        let o = nh * 4 + (g - nh) * 2;
        if hmtx.len() >= o + 2 {
            return (adv, u16_at(hmtx, o) as i16);
        }
        return (adv, 0);
    }
    (0, 0)
}

/// Mappings already in a font's cmap, per (platform, encoding).
pub fn cmap_mappings(f: &FontRef) -> BTreeMap<(u16, u16), BTreeMap<u32, u32>> {
    let mut out: BTreeMap<(u16, u16), BTreeMap<u32, u32>> = BTreeMap::new();
    if let Ok(cmap) = f.cmap() {
        for rec in cmap.encoding_records() {
            let key = (rec.platform_id() as u16, rec.encoding_id());
            if let Ok(st) = rec.subtable(cmap.offset_data()) {
                let m = out.entry(key).or_default();
                for (cp, g) in st.iter() {
                    if g.to_u32() != 0 && cp != 0xFFFF {
                        m.entry(cp).or_insert(g.to_u32());
                    }
                }
            }
        }
    }
    out
}

fn format4(m: &BTreeMap<u32, u32>) -> Vec<u8> {
    // one segment per run of consecutive codes with consecutive glyphs
    let mut segs: Vec<(u16, u16, i32)> = Vec::new(); // (start, end, delta)
    for (&c, &g) in m.iter().filter(|(c, _)| **c < 0xFFFF) {
        let (c, g) = (c as u16, g as i32);
        match segs.last_mut() {
            Some((_, end, delta)) if *end as u32 + 1 == c as u32 && g - c as i32 == *delta => *end = c,
            _ => segs.push((c, c, g - c as i32)),
        }
    }
    segs.push((0xFFFF, 0xFFFF, 1));
    let n = segs.len();
    let mut out = Vec::new();
    let len = 16 + n * 8;
    let pow: usize = 1usize << (usize::BITS - 1 - n.leading_zeros());
    let sr: usize = 2 * pow;
    out.extend(4u16.to_be_bytes());
    out.extend((len as u16).to_be_bytes());
    out.extend(0u16.to_be_bytes());
    out.extend(((n * 2) as u16).to_be_bytes());
    out.extend((sr as u16).to_be_bytes());
    out.extend((pow.trailing_zeros() as u16).to_be_bytes());
    out.extend(((n * 2 - sr) as u16).to_be_bytes());
    for s in &segs {
        out.extend(s.1.to_be_bytes());
    }
    out.extend(0u16.to_be_bytes());
    for s in &segs {
        out.extend(s.0.to_be_bytes());
    }
    for s in &segs {
        out.extend((s.2 as i16 as u16).to_be_bytes());
    }
    for _ in &segs {
        out.extend(0u16.to_be_bytes());
    }
    out
}

fn format12(m: &BTreeMap<u32, u32>) -> Vec<u8> {
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (&c, &g) in m {
        match groups.last_mut() {
            Some((s, e, sg)) if *e + 1 == c && *sg + (c - *s) == g => *e = c,
            _ => groups.push((c, c, g)),
        }
    }
    let mut out = Vec::new();
    out.extend(12u16.to_be_bytes());
    out.extend(0u16.to_be_bytes());
    out.extend(((16 + groups.len() * 12) as u32).to_be_bytes());
    out.extend(0u32.to_be_bytes());
    out.extend((groups.len() as u32).to_be_bytes());
    for (s, e, g) in groups {
        out.extend(s.to_be_bytes());
        out.extend(e.to_be_bytes());
        out.extend(g.to_be_bytes());
    }
    out
}

fn format6(m: &BTreeMap<u32, u32>) -> Vec<u8> {
    let first = *m.keys().next().unwrap_or(&0) as u16;
    let last = *m.keys().last().unwrap_or(&0) as u16;
    let count = (last - first + 1) as usize;
    let mut out = Vec::new();
    out.extend(6u16.to_be_bytes());
    out.extend(((10 + count * 2) as u16).to_be_bytes());
    out.extend(0u16.to_be_bytes());
    out.extend(first.to_be_bytes());
    out.extend((count as u16).to_be_bytes());
    for c in first..=last {
        out.extend((*m.get(&(c as u32)).unwrap_or(&0) as u16).to_be_bytes());
    }
    out
}

pub fn build_cmap(maps: &BTreeMap<(u16, u16), BTreeMap<u32, u32>>) -> Vec<u8> {
    let subs: Vec<((u16, u16), Vec<u8>)> = maps
        .iter()
        .filter(|(_, m)| !m.is_empty())
        .map(|(k, m)| {
            let data = if k.0 == 1 && m.keys().all(|&c| c < 256) {
                format6(m)
            } else if m.keys().any(|&c| c > 0xFFFE) || k == &(3, 10) {
                format12(m)
            } else {
                format4(m)
            };
            (*k, data)
        })
        .collect();
    let mut out = Vec::new();
    out.extend(0u16.to_be_bytes());
    out.extend((subs.len() as u16).to_be_bytes());
    let mut offset = 4 + subs.len() * 8;
    for (k, d) in &subs {
        out.extend(k.0.to_be_bytes());
        out.extend(k.1.to_be_bytes());
        out.extend((offset as u32).to_be_bytes());
        offset += d.len();
    }
    for (_, d) in subs {
        out.extend(d);
    }
    out
}

pub struct Grown {
    pub font: Vec<u8>,
    /// char → (new gid, advance in font units)
    pub added: HashMap<char, (u32, u16)>,
    pub units_per_em: u16,
}

/// Copy the glyphs for `chars` (and the parts they are built from) from
/// `source` into `subset`. `cmap_add`: extra cmap entries to write, given the
/// new gids: (platform, encoding) → code → gid.
pub fn add_glyphs(
    subset: &[u8],
    source: &[u8],
    chars: &[char],
    cmap_add: impl Fn(&HashMap<char, (u32, u16)>) -> Vec<((u16, u16), u32, u32)>,
) -> Result<Grown, String> {
    let sub = FontRef::new(subset).map_err(|e| format!("the embedded font can't be read ({e})"))?;
    let src = FontRef::new(source).map_err(|e| format!("the font file can't be read ({e})"))?;
    if table(&sub, b"glyf").is_none() || table(&src, b"glyf").is_none() {
        return Err("only TrueType outlines can be extended here".into());
    }
    let upem = sub.head().map_err(|e| e.to_string())?.units_per_em();
    if src.head().map_err(|e| e.to_string())?.units_per_em() != upem {
        return Err("the font file is a different version (its units per em differ)".into());
    }
    let src_ranges = glyph_ranges(&src)?;
    let sub_ranges = glyph_ranges(&sub)?;
    let src_glyf = table(&src, b"glyf").unwrap();
    let sub_glyf = table(&sub, b"glyf").unwrap();
    let src_cmap = src.cmap().map_err(|e| e.to_string())?;
    // what to copy
    let mut order: Vec<u32> = Vec::new();
    let mut new_id: HashMap<u32, u32> = HashMap::new();
    let mut next = sub_ranges.len() as u32;
    let mut roots: HashMap<char, u32> = HashMap::new();
    for &ch in chars {
        let g = src_cmap.map_codepoint(ch as u32).map(|g| g.to_u32()).filter(|&g| g != 0);
        let Some(g) = g else { return Err(format!("the font file has no {ch:?} either")) };
        roots.insert(ch, g);
        let mut stack = vec![g];
        while let Some(g) = stack.pop() {
            if new_id.contains_key(&g) {
                continue;
            }
            let (s, e) = *src_ranges.get(g as usize).ok_or("damaged font file")?;
            new_id.insert(g, next);
            order.push(g);
            next += 1;
            for (_, c) in components(src_glyf.get(s..e).ok_or("damaged font file")?) {
                stack.push(c as u32);
            }
        }
    }
    // glyf + loca (long)
    let mut glyf = Vec::with_capacity(sub_glyf.len() + order.len() * 200);
    let mut loca: Vec<u32> = Vec::new();
    for &(s, e) in &sub_ranges {
        loca.push(glyf.len() as u32);
        if e > s && e <= sub_glyf.len() {
            glyf.extend_from_slice(&sub_glyf[s..e]);
        }
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    for &g in &order {
        loca.push(glyf.len() as u32);
        let (s, e) = src_ranges[g as usize];
        let mut data = src_glyf.get(s..e).ok_or("damaged font file")?.to_vec();
        for (pos, c) in components(&data.clone()) {
            let nid = *new_id.get(&(c as u32)).ok_or("damaged font file")? as u16;
            data[pos..pos + 2].copy_from_slice(&nid.to_be_bytes());
        }
        glyf.extend(data);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    loca.push(glyf.len() as u32);
    let loca_bytes: Vec<u8> = loca.iter().flat_map(|v| v.to_be_bytes()).collect();
    // hmtx: every glyph gets a full record
    let total = sub_ranges.len() + order.len();
    let mut hmtx = Vec::with_capacity(total * 4);
    for g in 0..sub_ranges.len() as u32 {
        let (a, l) = h_metric(&sub, g);
        hmtx.extend(a.to_be_bytes());
        hmtx.extend(l.to_be_bytes());
    }
    let mut added = HashMap::new();
    for &g in &order {
        let (a, l) = h_metric(&src, g);
        hmtx.extend(a.to_be_bytes());
        hmtx.extend(l.to_be_bytes());
    }
    for (ch, g) in &roots {
        added.insert(*ch, (new_id[g], h_metric(&src, *g).0));
    }
    let mut hhea = table(&sub, b"hhea").ok_or("no hhea")?.to_vec();
    let mut maxp = table(&sub, b"maxp").ok_or("no maxp")?.to_vec();
    let mut head = table(&sub, b"head").ok_or("no head")?.to_vec();
    if hhea.len() < 36 || maxp.len() < 6 || head.len() < 52 {
        return Err("the embedded font is damaged (its header tables are cut short)".into());
    }
    hhea[34..36].copy_from_slice(&(total as u16).to_be_bytes());
    let max_adv = hmtx.chunks(4).map(|c| u16_at(c, 0)).max().unwrap_or(0);
    let old_max = u16_at(&hhea, 10);
    hhea[10..12].copy_from_slice(&max_adv.max(old_max).to_be_bytes());
    maxp[4..6].copy_from_slice(&(total as u16).to_be_bytes());
    if maxp.len() >= 32 {
        if let Some(sm) = table(&src, b"maxp").filter(|m| m.len() >= 32) {
            for o in (6..32).step_by(2) {
                let v = u16_at(&maxp, o).max(u16_at(sm, o));
                maxp[o..o + 2].copy_from_slice(&v.to_be_bytes());
            }
        }
    }
    head[50..52].copy_from_slice(&1u16.to_be_bytes());
    head[8..12].copy_from_slice(&[0, 0, 0, 0]);
    // cmap
    // new letters go into the lookup tables the font already has; a font
    // without any gets the ones viewers use for its kind
    let mut maps = cmap_mappings(&sub);
    let had: Vec<(u16, u16)> = maps.keys().copied().collect();
    let adds = cmap_add(&added);
    let fits = |k: &(u16, u16)| had.is_empty() || had.contains(k) || (k.0 == 0 && had.iter().any(|h| h.0 == 0));
    for (k, code, gid) in adds {
        if fits(&k) {
            maps.entry(k).or_default().insert(code, gid);
        }
    }
    let mut b = FontBuilder::new();
    b.add_raw(Tag::new(b"glyf"), glyf)
        .add_raw(Tag::new(b"loca"), loca_bytes)
        .add_raw(Tag::new(b"hmtx"), hmtx)
        .add_raw(Tag::new(b"hhea"), hhea)
        .add_raw(Tag::new(b"maxp"), maxp)
        .add_raw(Tag::new(b"head"), head);
    if !maps.is_empty() {
        b.add_raw(Tag::new(b"cmap"), build_cmap(&maps));
    }
    if let Some(post) = table(&sub, b"post") {
        // glyph names would no longer cover every glyph: keep the header only (format 3)
        if post.len() >= 32 {
            let mut p = post[..32].to_vec();
            p[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
            b.add_raw(Tag::new(b"post"), p);
        }
    }
    let keep: Vec<Tag> = sub
        .table_directory()
        .table_records()
        .iter()
        .map(|r| r.tag())
        .filter(|t| ![b"hdmx", b"LTSH", b"VDMX", b"vmtx", b"vhea", b"DSIG"].iter().any(|d| *t == Tag::new(d)))
        .collect();
    for t in keep {
        if !b.contains(t) {
            if let Some(d) = sub.table_data(t) {
                b.add_raw(t, d.as_bytes().to_vec());
            }
        }
    }
    let font = b.build();
    FontRef::new(&font).map_err(|e| format!("the extended font didn't come out readable ({e})"))?;
    Ok(Grown { font, added, units_per_em: upem })
}

/// Do two fonts draw the same outlines for the glyphs `pairs` (subset gid, source gid)?
pub fn same_outlines(subset: &[u8], source: &[u8], pairs: &[(u32, u32)]) -> bool {
    let (Ok(a), Ok(b)) = (FontRef::new(subset), FontRef::new(source)) else { return false };
    let (Ok(ra), Ok(rb)) = (glyph_ranges(&a), glyph_ranges(&b)) else { return false };
    let (Some(ga), Some(gb)) = (table(&a, b"glyf"), table(&b, b"glyf")) else { return false };
    let mut compared = 0;
    for &(x, y) in pairs {
        let (Some(&(s1, e1)), Some(&(s2, e2))) = (ra.get(x as usize), rb.get(y as usize)) else { return false };
        if e1 <= s1 || e2 <= s2 {
            continue;
        }
        let (Some(d1), Some(d2)) = (ga.get(s1..e1), gb.get(s2..e2)) else { return false };
        // composites refer to other glyph ids, which a subset renumbers: compare simple glyphs only
        if i16_head(d1) < 0 || i16_head(d2) < 0 {
            continue;
        }
        // a glyph that can't be read proves nothing
        if outline_points(d1).is_none() {
            return false;
        }
        if outline_points(d1) != outline_points(d2) {
            return false;
        }
        compared += 1;
    }
    compared > 0
}

/// The character whose glyph in `source` draws exactly the outline of glyph
/// `gid` in `subset` (composite glyphs and CFF included); None when none does.
pub fn char_with_outline(subset: &[u8], gid: u32, source: &[u8]) -> Option<char> {
    use skrifa::MetadataProvider;
    let (a, b) = (skrifa::FontRef::new(subset).ok()?, skrifa::FontRef::new(source).ok()?);
    let want = drawn(&a, gid)?;
    if want.is_empty() {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for (cp, g) in b.charmap().mappings() {
        if !seen.insert(g.to_u32()) {
            continue;
        }
        if drawn(&b, g.to_u32()).as_ref() == Some(&want) {
            // the lowest code point drawing it (a glyph can serve several characters)
            let c = b.charmap().mappings().filter(|(_, h)| *h == g).filter_map(|(c, _)| char::from_u32(c)).filter(|c| !c.is_control()).min();
            if c.is_some() {
                return c;
            }
            let _ = cp;
        }
    }
    None
}

/// The path a glyph draws, in font units.
fn drawn(f: &skrifa::FontRef, gid: u32) -> Option<Vec<(u8, i32, i32)>> {
    use skrifa::MetadataProvider;
    use skrifa::outline::{DrawSettings, OutlinePen};
    struct P(Vec<(u8, i32, i32)>);
    impl OutlinePen for P {
        fn move_to(&mut self, x: f32, y: f32) { self.0.push((b'M', x.round() as i32, y.round() as i32)); }
        fn line_to(&mut self, x: f32, y: f32) { self.0.push((b'L', x.round() as i32, y.round() as i32)); }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            self.0.push((b'Q', x1.round() as i32, y1.round() as i32));
            self.0.push((b'q', x.round() as i32, y.round() as i32));
        }
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            self.0.push((b'C', x1.round() as i32, y1.round() as i32));
            self.0.push((b'c', x2.round() as i32, y2.round() as i32));
            self.0.push((b'k', x.round() as i32, y.round() as i32));
        }
        fn close(&mut self) { self.0.push((b'Z', 0, 0)); }
    }
    let g = f.outline_glyphs().get(skrifa::GlyphId::new(gid))?;
    let mut pen = P(Vec::new());
    g.draw(DrawSettings::unhinted(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default()), &mut pen).ok()?;
    Some(pen.0)
}

/// Contour ends and point coordinates of a simple glyph (instructions ignored).
fn outline_points(g: &[u8]) -> Option<(Vec<u16>, Vec<(i32, i32, bool)>)> {
    let rd = |o: usize| -> Option<u16> { g.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]])) };
    let n = rd(0)? as i16;
    if n < 0 {
        return None;
    }
    let n = n as usize;
    let mut p = 10;
    let mut ends = Vec::with_capacity(n);
    for _ in 0..n {
        ends.push(rd(p)?);
        p += 2;
    }
    let pts = ends.last().map(|&e| e as usize + 1).unwrap_or(0);
    let il = rd(p)? as usize;
    p += 2 + il;
    let mut flags = Vec::with_capacity(pts);
    while flags.len() < pts {
        let f = *g.get(p)?;
        p += 1;
        flags.push(f);
        if f & 8 != 0 {
            let r = *g.get(p)?;
            p += 1;
            for _ in 0..r {
                flags.push(f);
            }
        }
    }
    let mut xs = Vec::with_capacity(pts);
    let mut v = 0i32;
    for &f in &flags {
        if f & 2 != 0 {
            let d = *g.get(p)? as i32;
            p += 1;
            v += if f & 16 != 0 { d } else { -d };
        } else if f & 16 == 0 {
            v += i16::from_be_bytes([*g.get(p)?, *g.get(p + 1)?]) as i32;
            p += 2;
        }
        xs.push(v);
    }
    let mut ys = Vec::with_capacity(pts);
    v = 0;
    for &f in &flags {
        if f & 4 != 0 {
            let d = *g.get(p)? as i32;
            p += 1;
            v += if f & 32 != 0 { d } else { -d };
        } else if f & 32 == 0 {
            v += i16::from_be_bytes([*g.get(p)?, *g.get(p + 1)?]) as i32;
            p += 2;
        }
        ys.push(v);
    }
    Some((ends, xs.into_iter().zip(ys).zip(flags).map(|((x, y), f)| (x, y, f & 1 != 0)).collect()))
}

pub fn gid_for_char(font: &[u8], ch: char) -> Option<u32> {
    let f = FontRef::new(font).ok()?;
    f.cmap().ok()?.map_codepoint(ch as u32).map(|g| g.to_u32()).filter(|&g| g != 0)
}

pub fn num_glyphs(font: &[u8]) -> u32 {
    FontRef::new(font).ok().and_then(|f| f.maxp().ok()).map(|m| m.num_glyphs() as u32).unwrap_or(0)
}

pub fn has_outline(font: &[u8], gid: u32) -> bool {
    let Ok(f) = FontRef::new(font) else { return false };
    let (Ok(loca), Ok(glyf)) = (f.loca(None), f.glyf()) else { return false };
    matches!(loca.get_glyf(GlyphId::new(gid), &glyf), Ok(Some(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Embedded fonts are often cut short or damaged: every such font must be
    /// refused or read, never stop the engine.
    #[test]
    fn damaged_fonts_are_refused_not_fatal() {
        let Ok(full) = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf") else { return };
        let pairs: Vec<(u32, u32)> = (1..120).map(|g| (g, g)).collect();
        assert!(same_outlines(&full, &full, &pairs));
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..45 {
            let mut bad = full.clone();
            match round % 3 {
                // cut short
                0 => bad.truncate(next() as usize % full.len()),
                // a few wrong bytes, most of them in the table directory and headers
                1 => {
                    for _ in 0..8 {
                        let at = next() as usize % if round % 2 == 0 { 1024 } else { full.len() };
                        bad[at] = next() as u8;
                    }
                }
                // a wrong byte in every table of offsets
                _ => {
                    for _ in 0..64 {
                        let at = next() as usize % full.len();
                        bad[at] = 0xFF;
                    }
                }
            }
            let _ = same_outlines(&bad, &full, &pairs);
            let _ = same_outlines(&full, &bad, &pairs);
            let _ = add_glyphs(&bad, &full, &['é', 'ß'], |_| Vec::new());
            let _ = add_glyphs(&full, &bad, &['é', 'ß'], |_| Vec::new());
            // (walks every glyph of the font: a few rounds are enough)
            if round % 15 == 0 {
                let _ = char_with_outline(&bad, 40, &full);
            }
            let _ = has_outline(&bad, 40);
        }
    }
}
