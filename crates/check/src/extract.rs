//! What a page shows, read by hayro's own interpreter: every glyph with its
//! text, box, font and outline, plus images, annotations and links.
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_syntax::Pdf;
use hayro::hayro_interpret::hayro_syntax::object::{Array, Dict, Name};
use hayro::hayro_interpret::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, interpret_page,
};

#[derive(Debug, Clone)]
pub struct G {
    pub text: String,
    /// box in page space (points, top-left origin, rotation applied)
    pub bbox: Rect,
    pub origin: Point,
    /// baseline direction
    pub dir: (f64, f64),
    pub size: f64,
    /// PostScript name without subset prefix ("" if unknown)
    pub font: String,
    /// outline in 1000-unit glyph space; None for Type3 / unreadable
    pub outline: Option<Vec<(f64, f64)>>,
    pub draws: bool,
    /// glyph space → page space
    pub t: Affine,
    /// advance in glyph units (1000 per em)
    pub adv: f64,
    /// not cut away by a clipping area (its middle is inside every clip)
    pub visible: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PageInfo {
    pub width: f64,
    pub height: f64,
    pub rotation: u32,
    pub glyphs: Vec<G>,
    pub images: usize,
    pub annots: usize,
    pub links: usize,
}

fn strip_subset(name: &str) -> &str {
    let b = name.as_bytes();
    if b.len() > 7 && b[6] == b'+' && b[..6].iter().all(|c| c.is_ascii_uppercase()) { &name[7..] } else { name }
}

fn points(p: &BezPath) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    for el in p.elements() {
        match el {
            PathEl::MoveTo(a) | PathEl::LineTo(a) => v.push((a.x, a.y)),
            PathEl::QuadTo(a, b) => v.extend([(a.x, a.y), (b.x, b.y)]),
            PathEl::CurveTo(a, b, c) => v.extend([(a.x, a.y), (b.x, b.y), (c.x, c.y)]),
            PathEl::ClosePath => v.push((f64::NAN, f64::NAN)),
        }
    }
    v
}

#[derive(Default)]
struct Collect {
    glyphs: Vec<G>,
    images: usize,
    /// paths drawn by a Type3 glyph being measured
    t3: Vec<BezPath>,
    /// clip paths in force (page space)
    clips: Vec<BezPath>,
}

impl<'a> Device<'a> for Collect {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
        self.t3.push(props.transform * path.clone());
    }
    fn push_clip_path(&mut self, c: &ClipPath) {
        self.clips.push(c.path.clone());
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let glyphs = run.glyphs();
        for (i, pg) in glyphs.iter().enumerate() {
            let t: Affine = props.transform * pg.transform();
            let text = match pg.as_unicode() {
                Some(hayro::hayro_interpret::hayro_cmap::BfString::Char(c)) => c.to_string(),
                Some(hayro::hayro_interpret::hayro_cmap::BfString::String(s)) => s,
                None => char::from_u32(pg.char_code()).map(String::from).unwrap_or_default(),
            };
            let (outline, font, ink) = match &**pg {
                Glyph::Outline(o) => {
                    let p = o.outline();
                    let font = o.font_data().and_then(|f| f.postscript_name).map(|n| strip_subset(&n).to_string()).unwrap_or_default();
                    let ink = if p.elements().is_empty() { None } else { Some(p.bounding_box()) };
                    (Some(points(&p)), font, ink)
                }
                Glyph::Type3(g) => {
                    let mut sub = Collect::default();
                    g.interpret(&mut sub, Affine::IDENTITY, Affine::IDENTITY, &props.paint);
                    let mut ink: Option<Rect> = None;
                    for p in &sub.t3 {
                        let b = p.bounding_box();
                        ink = Some(ink.map_or(b, |r| r.union(b)));
                    }
                    let pts: Vec<(f64, f64)> = sub.t3.iter().flat_map(points).collect();
                    (Some(pts), String::new(), ink)
                }
            };
            // a glyph the PDF leaves unnamed (a control code): named by the same font
            // on this device when one draws exactly this outline, as the editor does
            let text = match (&outline, text.chars().next()) {
                (Some(pts), Some(c)) if text.chars().count() == 1 && c.is_control() && !font.is_empty() => {
                    pdfedit::refs::char_for_outline(&font, pts).map(String::from).unwrap_or(text)
                }
                _ => text,
            };
            // advance: to the next glyph of the run, else the ink width
            let adv = glyphs.get(i + 1).map(|n| {
                let o = (props.transform * n.transform()) * Point::ZERO;
                let here = t * Point::ZERO;
                let inv = t.inverse();
                let _ = here;
                (inv * o).x
            });
            let adv = adv.filter(|a| *a > 0.0 && *a < 2000.0).unwrap_or_else(|| ink.map(|r| r.x1.max(0.0)).unwrap_or(500.0));
            let em = Rect::new(0.0, -220.0, adv, 900.0);
            let glyph_box = ink.map_or(em, |r| em.union(r));
            let bbox = t.transform_rect_bbox(glyph_box);
            let o = t * Point::ZERO;
            let x1 = t * Point::new(1000.0, 0.0);
            let y1 = t * Point::new(0.0, 1000.0);
            let len = ((x1.x - o.x).powi(2) + (x1.y - o.y).powi(2)).sqrt().max(1e-9);
            let size = ((y1.x - o.x).powi(2) + (y1.y - o.y).powi(2)).sqrt();
            let draws = ink.is_some();
            let mid = t * Point::new(adv / 2.0, 300.0);
            let visible = self.clips.iter().all(|c| c.contains(mid));
            self.glyphs.push(G { text, bbox, origin: o, dir: ((x1.x - o.x) / len, (x1.y - o.y) / len), size, font, outline, draws, t, adv, visible });
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {
        self.images += 1;
    }
    fn pop_clip(&mut self) {
        self.clips.pop();
    }
    fn pop_transparency_group(&mut self) {}
}

pub fn open(bytes: &[u8], password: Option<&str>) -> Result<Pdf, String> {
    Pdf::new_with_password(bytes.to_vec(), password.unwrap_or("")).map_err(|e| e.to_string())
}

pub fn pages(pdf: &Pdf) -> Vec<PageInfo> {
    let cache = InterpreterCache::new();
    let mut out = Vec::new();
    for page in pdf.pages().iter() {
        let (w, h) = page.render_dimensions();
        let t = page.initial_transform(true).to_kurbo();
        let mut ctx = Context::new(t, Rect::new(0.0, 0.0, w as f64, h as f64), &cache, page.xref(), InterpreterSettings::default());
        let mut dev = Collect::default();
        interpret_page(page, &mut ctx, &mut dev);
        let (mut annots, mut links) = (0, 0);
        if let Some(arr) = page.raw().get::<Array<'_>>(b"Annots".as_slice()) {
            for a in arr.iter::<Dict<'_>>() {
                annots += 1;
                if a.get::<Name<'_>>(b"Subtype".as_slice()).is_some_and(|n| n.as_ref() == b"Link") {
                    links += 1;
                }
            }
        }
        let rotation = match page.rotation() {
            hayro::hayro_interpret::hayro_syntax::page::Rotation::None => 0,
            hayro::hayro_interpret::hayro_syntax::page::Rotation::Horizontal => 90,
            hayro::hayro_interpret::hayro_syntax::page::Rotation::Flipped => 180,
            hayro::hayro_interpret::hayro_syntax::page::Rotation::FlippedHorizontal => 270,
        };
        out.push(PageInfo { width: w as f64, height: h as f64, rotation, glyphs: dev.glyphs, images: dev.images, annots, links });
    }
    out
}
