//! Reference fonts: whole fonts on this device (added by the user), used to tell
//! which character a PDF's glyph is when the PDF itself doesn't say. A glyph is
//! only named when its outline matches the same-named font's glyph exactly.
use std::cell::RefCell;
use std::sync::Arc;

thread_local! {
    static REFS: RefCell<Vec<(Vec<String>, Arc<Vec<u8>>)>> = const { RefCell::new(Vec::new()) };
}

pub fn add(names: Vec<String>, data: Arc<Vec<u8>>) {
    REFS.with(|r| r.borrow_mut().push((names, data)));
}

/// Fonts whose name matches `base_font` (subset prefix ignored).
pub fn find(base_font: &str) -> Vec<Arc<Vec<u8>>> {
    let base = match base_font.split_once('+') {
        Some((p, rest)) if p.len() == 6 && p.chars().all(|c| c.is_ascii_uppercase()) => rest,
        _ => base_font,
    };
    let want = crate::extend::norm_name(base);
    REFS.with(|r| r.borrow().iter().filter(|(n, _)| n.iter().any(|n| crate::extend::norm_name(n) == want)).map(|(_, d)| d.clone()).collect())
}

/// The character a same-named font on this device draws with exactly these
/// outline points (1000 units per em, as a PDF draws glyphs; NaN marks a
/// closed contour). For glyphs a PDF leaves unnamed.
pub fn char_for_outline(base_font: &str, pts: &[(f64, f64)]) -> Option<char> {
    if pts.is_empty() {
        return None;
    }
    thread_local! {
        static SEEN: RefCell<std::collections::HashMap<(String, Vec<(i64, i64)>), Option<char>>> = RefCell::new(Default::default());
    }
    let key = (base_font.to_string(), pts.iter().map(|&(x, y)| if x.is_nan() { (i64::MIN, 0) } else { ((x * 64.0).round() as i64, (y * 64.0).round() as i64) }).collect::<Vec<_>>());
    if let Some(hit) = SEEN.with(|s| s.borrow().get(&key).copied()) {
        return hit;
    }
    let found = find(base_font).iter().find_map(|data| {
        use skrifa::MetadataProvider;
        let f = skrifa::FontRef::new(data).ok()?;
        let glyphs = f.outline_glyphs();
        let mut best: Option<char> = None;
        for (cp, g) in f.charmap().mappings() {
            let Some(c) = char::from_u32(cp).filter(|c| !c.is_control()) else { continue };
            if best.is_some_and(|b| b <= c) {
                continue;
            }
            let Some(og) = glyphs.get(g) else { continue };
            let mut pen = Pts(Vec::new());
            let size = skrifa::instance::Size::new(1000.0);
            if og.draw(skrifa::outline::DrawSettings::unhinted(size, skrifa::instance::LocationRef::default()), &mut pen).is_err() {
                continue;
            }
            let same = pen.0.len() == pts.len()
                && pen.0.iter().zip(pts).all(|(a, b)| (a.0.is_nan() && b.0.is_nan()) || ((a.0 - b.0).abs() < 0.02 && (a.1 - b.1).abs() < 0.02));
            if same {
                best = Some(c);
            }
        }
        best
    });
    SEEN.with(|s| s.borrow_mut().insert(key, found));
    found
}

struct Pts(Vec<(f64, f64)>);

impl skrifa::outline::OutlinePen for Pts {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push((x as f64, y as f64));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push((x as f64, y as f64));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.extend([(x1 as f64, y1 as f64), (x as f64, y as f64)]);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.extend([(x1 as f64, y1 as f64), (x2 as f64, y2 as f64), (x as f64, y as f64)]);
    }
    fn close(&mut self) {
        self.0.push((f64::NAN, f64::NAN));
    }
}
