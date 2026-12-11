//! cargo run -p check --example glyphs -- A.pdf B.pdf PAGE X0 Y0 X1 Y1
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let page: usize = a[2].parse().unwrap();
    let r: Vec<f64> = a[3..7].iter().map(|v| v.parse().unwrap()).collect();
    for f in [&a[0], &a[1]] {
        let pdf = check::extract::open(&std::fs::read(f).unwrap(), None).unwrap();
        let p = &check::extract::pages(&pdf)[page];
        println!("== {f}");
        for g in &p.glyphs {
            if g.bbox.x1 >= r[0] && g.bbox.x0 <= r[2] && g.bbox.y1 >= r[1] && g.bbox.y0 <= r[3] {
                println!("{:?} at ({:.3},{:.3}) size {:.2} font {} adv {:.1} draws {}", g.text, g.origin.x, g.origin.y, g.size, g.font, g.adv, g.draws);
            }
        }
    }
}
