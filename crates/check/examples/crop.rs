//! cargo run -p check --example crop -- A.pdf B.pdf PAGE X0 Y0 X1 Y1 OUT_PREFIX  (pt, top-left)
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let page: usize = a[2].parse().unwrap();
    let r: Vec<f64> = a[3..7].iter().map(|v| v.parse().unwrap()).collect();
    for (k, f) in [&a[0], &a[1]].iter().enumerate() {
        let pdf = hayro::hayro_syntax::Pdf::new(std::fs::read(f).unwrap()).unwrap();
        let p = pdf.pages().get(page).unwrap();
        let pix = hayro::render(p, &hayro::RenderCache::new(), &Default::default(), &Default::default(),
            &hayro::PixmapSettings { x_scale: 8.0, y_scale: 8.0, bg_color: hayro::vello_cpu::color::palette::css::WHITE });
        let w = pix.width() as usize;
        let d = pix.data_as_u8_slice();
        let (x0, y0, x1, y1) = ((r[0] * 8.0) as usize, (r[1] * 8.0) as usize, (r[2] * 8.0) as usize, (r[3] * 8.0) as usize);
        let mut out = format!("P2\n{} {}\n255\n", x1 - x0, y1 - y0);
        for y in y0..y1 { for x in x0..x1 { let i = (y * w + x) * 4; out += &format!("{} ", (d[i] as u32 * 299 + d[i+1] as u32 * 587 + d[i+2] as u32 * 114) / 1000); } out += "\n"; }
        std::fs::write(format!("{}{}.pgm", a[7], k), out).unwrap();
    }
}
