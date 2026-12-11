//! The checker passes good results and catches bad ones.
use pdfedit::replace::{Options, replace_all};
use pdfedit::{pdf, rules::Rule};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn fonts() -> pdfedit::extend::DirFonts {
    pdfedit::extend::DirFonts::new(vec!["/usr/share/fonts".into()])
}

fn replaced(name: &str, rules: &[Rule]) -> (Vec<u8>, Vec<u8>, Vec<String>) {
    let org = fixture(name);
    let mut doc = pdf::open(&org, None).unwrap();
    let out = replace_all(&mut doc, rules, &Options::default(), &fonts());
    assert!(out.edits.iter().all(|e| e.success));
    let news = out.edits.iter().map(|e| e.new.clone()).collect();
    (org, pdf::save(&mut doc).unwrap(), news)
}

#[test]
fn good_results_pass() {
    let r = [Rule::new("2024", "2026", false, false, false).unwrap()];
    for f in ["report.pdf", "gs_report.pdf", "chrome.pdf"] {
        let (org, out, news) = replaced(f, &r);
        let rep = check::verify_replace(&org, &out, None, &r, &news);
        assert!(rep.ok(), "{f}: {:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    }
}

#[test]
fn catches_a_missed_replacement() {
    let r = [Rule::new("2024", "2026", false, false, false).unwrap()];
    let (org, out, news) = replaced("report.pdf", &r);
    let more = [r[0].clone(), Rule::new("Widget", "Gizmo", false, false, false).unwrap()];
    let rep = check::verify_replace(&org, &out, None, &more, &news);
    assert!(rep.checks.iter().any(|c| c.name == "text" && !c.ok));
}

#[test]
fn catches_collateral_damage() {
    let r = [Rule::new("2024", "2026", false, false, false).unwrap()];
    let (org, out, news) = replaced("report.pdf", &r);
    // draw a black box in an empty corner of page 1
    let mut doc = pdf::open(&out, None).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let mut content = doc.get_page_content(page);
    content.extend_from_slice(b"\nq 0 g 20 20 30 30 re f Q\n");
    doc.change_page_content(page, content).unwrap();
    let bad = pdf::save(&mut doc).unwrap();
    let rep = check::verify_replace(&org, &bad, None, &r, &news);
    assert!(rep.checks.iter().any(|c| c.name == "collateral" && !c.ok), "{:#?}", rep.checks);
}

#[test]
fn changes_box_only_the_new_letters() {
    let r = [Rule::new("Widget A", "Widget Z", false, false, false).unwrap()];
    let (org, out, _) = replaced("report.pdf", &r);
    let ch = check::changes::page_changes(&org, &out, 0, None).unwrap();
    assert_eq!(ch.added.len(), 1, "{ch:?}");
    assert_eq!(ch.removed.len(), 1);
    assert!(ch.other.is_empty(), "{ch:?}");
    let [x0, _, x1, _] = ch.added[0];
    assert!(x1 - x0 < 0.03, "only one letter: {ch:?}");
    let same = check::changes::page_changes(&org, &org, 0, None).unwrap();
    assert_eq!(same, Default::default());
}

#[test]
fn edits_verify_and_wrong_edits_are_caught() {
    use pdfedit::replace::{LineEdit, edit_lines};
    let org = fixture("report.pdf");
    let mut doc = pdf::open(&org, None).unwrap();
    let lines = pdfedit::lines::page_lines(&doc, 0).unwrap();
    let l = lines.iter().find(|l| l.text.starts_with("Printed in")).unwrap().clone();
    let new = l.text.replace("2024", "2031");
    let out = edit_lines(&mut doc, &[LineEdit { line_id: l.id.clone(), old: l.text.clone(), new: new.clone() }], &Options::default(), &fonts()).unwrap();
    assert!(out.iter().all(|e| e.success), "{out:?}");
    let bytes = pdf::save(&mut doc).unwrap();
    let exp = vec![check::Expected { page: 0, rect: l.rect, old: l.text.clone(), new: new.clone() }];
    let rep = check::verify_edits(&org, &bytes, None, &exp, &[], &[], &Default::default());
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // claiming a different new text is caught
    let wrong = vec![check::Expected { page: 0, rect: l.rect, old: l.text.clone(), new: l.text.replace("2024", "2099") }];
    let rep = check::verify_edits(&org, &bytes, None, &wrong, &[], &[], &Default::default());
    assert!(rep.checks.iter().any(|c| c.name == "text" && !c.ok));
    // not declaring the edit at all is caught
    let rep = check::verify_edits(&org, &bytes, None, &[], &[], &[], &Default::default());
    assert!(!rep.ok());
}

#[test]
fn new_text_in_a_document_font_verifies() {
    use pdfedit::addtext::{NewText, add_text, document_fonts};
    let org = fixture("report.pdf");
    let mut doc = pdf::open(&org, None).unwrap();
    let fonts = document_fonts(&doc);
    let sans = fonts.iter().find(|f| f.usable && f.name.contains("DejaVuSans")).expect("a usable font");
    assert!(fonts.iter().any(|f| !f.usable && !f.reason.is_empty()) || fonts.iter().all(|f| f.usable));
    // page 1 (upright) and page 2 (turned): text must read upright where it is placed
    let items = vec![
        NewText::plain(0, &sans.key, 14.0, [0.1, 0.2, 0.6], 60.0, 760.0, "Added note 2026 ü"),
        NewText::plain(1, &sans.key, 12.0, [0.0, 0.0, 0.0], 100.0, 300.0, "Sideways page note"),
    ];
    let res = add_text(&mut doc, &items, &fonts_src());
    assert!(res.iter().all(|r| r.ok), "{res:#?}");
    let bytes = pdf::save(&mut doc).unwrap();
    let added: Vec<check::Added> = items.iter().zip(&res).map(|(i, r)| check::Added { page: i.page, rect: r.rect.unwrap(), text: i.text.clone(), moved: false, old_rect: None }).collect();
    let rep = check::verify_edits(&org, &bytes, None, &[], &added, &[], &Default::default());
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // the new line reads upright on the shown page (listed horizontally)
    let doc2 = pdf::open(&bytes, None).unwrap();
    let l = pdfedit::lines::page_lines(&doc2, 1).unwrap().into_iter().find(|l| l.text == "Sideways page note").expect("listed");
    assert!((l.dir[0] - 1.0).abs() < 1e-6, "{:?}", l.dir);
    assert!((l.origin[0] - 100.0).abs() < 0.01 && (l.origin[1] - 300.0).abs() < 0.01, "{:?}", l.origin);
}

fn fonts_src() -> pdfedit::extend::DirFonts {
    fonts()
}

fn verify_outcome(org: &[u8], bytes: &[u8], o: &pdfedit::edit::Outcome) -> check::Report {
    let exp: Vec<check::Expected> = o.expected.iter().map(|e| check::Expected { page: e.page, rect: e.rect, old: e.old.clone(), new: e.new.clone() }).collect();
    let add: Vec<check::Added> = o.expect_added.iter().map(|e| check::Added { page: e.page, rect: e.rect, text: e.text.clone(), moved: e.moved, old_rect: None }).collect();
    check::verify_edits(org, bytes, None, &exp, &add, &[], &Default::default())
}

#[test]
fn moves_resizes_and_recolours_verify() {
    use pdfedit::relocate::Move;
    let org = fixture("report.pdf");
    for (page, pick, dx, dy, size, color) in [
        (0usize, "Printed in", 40.0, 30.0, None, None),
        (0, "Est.", 200.0, 0.0, Some(20.0), Some([0.8, 0.1, 0.1])),
        (2, "APPROVED", -30.0, 40.0, None, None),          // inside a shared stamp: moves everywhere
        (1, "Rotated page", 0.0, 40.0, None, None),        // a turned page
    ] {
        let mut doc = pdf::open(&org, None).unwrap();
        let lines = pdfedit::lines::page_lines(&doc, page).unwrap();
        let l = lines.iter().find(|l| l.text.starts_with(pick)).unwrap_or_else(|| panic!("{pick}: {:?}", lines.iter().map(|l| &l.text).collect::<Vec<_>>())).clone();
        let mv = Move { line_id: l.id.clone(), old: l.text.clone(), page, x: l.origin[0] + dx, y: l.origin[1] + dy, size, color };
        let o = pdfedit::edit::run(&mut doc, &[], &[mv], &[], &Options::default(), &fonts()).unwrap();
        assert!(o.errors.is_empty(), "{pick}: {:?}", o.errors);
        let bytes = pdf::save(&mut doc).unwrap();
        let rep = verify_outcome(&org, &bytes, &o);
        assert!(rep.ok(), "{pick}: {:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
        // it is where it was asked to be
        let d2 = pdf::open(&bytes, None).unwrap();
        // (a shared stamp is listed once per placement: one of them is the one moved)
        let same: Vec<_> = pdfedit::lines::page_lines(&d2, page).unwrap().into_iter().filter(|x| x.text == l.text).collect();
        assert!(!same.is_empty(), "{pick}: moved line listed");
        let moved = same.iter().find(|m| (m.origin[0] - (l.origin[0] + dx)).abs() < 0.05 && (m.origin[1] - (l.origin[1] + dy)).abs() < 0.05)
            .unwrap_or_else(|| panic!("{pick}: {:?} vs {:?}", same.iter().map(|m| m.origin).collect::<Vec<_>>(), (l.origin[0] + dx, l.origin[1] + dy)));
        if let Some(s) = size {
            assert!((moved.size - s).abs() < 0.05, "{pick}: size {}", moved.size);
        }
    }
}

#[test]
fn graphics_and_image_edits_verify() {
    use pdfedit::graphics::{ImageAction, ImageOp, Item, Kind, Picture, page_images};
    let org = fixture("report.pdf");
    let mut doc = pdf::open(&org, None).unwrap();
    let logo = page_images(&doc, 0).unwrap().into_iter().next().expect("the logo");
    let px = Picture { width: 4, height: 2, rgba: [30u8, 160, 60, 255].repeat(6).into_iter().chain([0u8, 0, 0, 0].repeat(2)).collect(), jpeg: None };
    let item = |kind, rect: Option<[f64; 4]>, points: Vec<Vec<[f64; 2]>>| Item { kind, page: 0, rect, points, color: [0.0, 0.0, 1.0], width: 2.0, fill: None, opacity: 0.4 };
    let items = vec![
        item(Kind::Image(px), Some([100.0, 600.0, 180.0, 640.0]), vec![]),
        item(Kind::Ink, None, vec![vec![[100.0, 650.0], [130.0, 670.0], [160.0, 655.0]]]),
        item(Kind::Line, None, vec![vec![[200.0, 650.0], [280.0, 690.0]]]),
        item(Kind::Rect, Some([300.0, 600.0, 360.0, 640.0]), vec![]),
        item(Kind::Ellipse, Some([380.0, 600.0, 450.0, 650.0]), vec![]),
        item(Kind::Highlight, Some([70.0, 120.0, 300.0, 140.0]), vec![]),
        item(Kind::Whiteout, Some([70.0, 700.0, 200.0, 715.0]), vec![]),
    ];
    let moved = [logo.rect[0] - 200.0, logo.rect[1] + 500.0, logo.rect[2] - 200.0, logo.rect[3] + 500.0];
    let o = pdfedit::edit::run_all(&mut doc, &[], &[], &[], &[ImageOp { id: logo.id.clone(), action: ImageAction::Move(moved) }], &items, &Options::default(), &fonts()).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let bytes = pdf::save(&mut doc).unwrap();
    let rep = check::verify_edits(&org, &bytes, None, &[], &[], &o.regions, &o.image_delta);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    let d2 = pdf::open(&bytes, None).unwrap();
    let imgs = page_images(&d2, 0).unwrap();
    assert!(imgs.iter().any(|i| (i.rect[0] - moved[0]).abs() < 0.05 && (i.rect[1] - moved[1]).abs() < 0.05), "{imgs:?}");
    // a drawing outside its declared area is caught
    let rep = check::verify_edits(&org, &bytes, None, &[], &[], &[], &o.image_delta);
    assert!(rep.checks.iter().any(|c| c.name == "collateral" && !c.ok));
    // deleting the logo: one image fewer, verified
    let mut doc = pdf::open(&org, None).unwrap();
    let o = pdfedit::edit::run_all(&mut doc, &[], &[], &[], &[ImageOp { id: logo.id.clone(), action: ImageAction::Delete }], &[], &Options::default(), &fonts()).unwrap();
    let bytes = pdf::save(&mut doc).unwrap();
    assert_eq!(o.image_delta.get(&0), Some(&-1));
    let rep = check::verify_edits(&org, &bytes, None, &[], &[], &o.regions, &o.image_delta);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // an undeclared deletion fails the structure check
    let rep = check::verify_edits(&org, &bytes, None, &[], &[], &o.regions, &Default::default());
    assert!(rep.checks.iter().any(|c| c.name == "structure" && !c.ok));
}

#[test]
fn paragraphs_rewrap_and_verify() {
    use pdfedit::paragraphs::{paragraphs, rewrap};
    let org = fixture("report.pdf");
    let doc = pdf::open(&org, None).unwrap();
    let mut found = Vec::new();
    for p in 0..doc.get_pages().len() {
        found.extend(paragraphs(&doc, p).unwrap());
    }
    assert!(!found.is_empty(), "the fixture has a paragraph");
    for para in found {
        let new = para.text.replace('\n', " ").replace("2024", "2031") + " More words added to make it longer.";
        let mut doc = pdf::open(&org, None).unwrap();
        let r = match rewrap(&mut doc, &para.id, &para.text, &new, &fonts()) {
            Ok(r) => r,
            Err(e) => panic!("{:?}: {e}", para.text),
        };
        let bytes = pdf::save(&mut doc).unwrap();
        let exp: Vec<check::Expected> = r.old_lines.iter().map(|(p, rect, t)| check::Expected { page: *p, rect: *rect, old: t.clone(), new: String::new() }).collect();
        let add = vec![check::Added { page: para.page, rect: r.region, text: new.clone(), moved: false, old_rect: Some(para.rect) }];
        let rep = check::verify_edits(&org, &bytes, None, &exp, &add, &[], &Default::default());
        assert!(rep.ok(), "{:?} ({} → {} lines): {:#?}", para.text, para.lines, r.new_lines, rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    }
}

#[test]
fn page_tools_verify() {
    use pdfedit::pages::{Entry, build};
    let org = fixture("report.pdf");
    let other = fixture("chrome.pdf");
    let main = pdf::open(&org, None).unwrap();
    let mut others = std::collections::HashMap::new();
    others.insert("a".to_string(), pdf::open(&other, None).unwrap());
    let plan = vec![
        Entry::Page { src: "doc".into(), page: 2, rotate: 0 },
        Entry::Page { src: "doc".into(), page: 0, rotate: 90 },
        Entry::Blank { width: 300.0, height: 400.0 },
        Entry::Page { src: "a".into(), page: 0, rotate: 0 },
        Entry::Page { src: "doc".into(), page: 1, rotate: 270 },
    ];
    let out = build(main, others, &plan).unwrap();
    let want: Vec<check::Planned> = plan
        .iter()
        .map(|e| match e {
            Entry::Blank { .. } => check::Planned::Blank,
            Entry::Page { src, page, rotate } => check::Planned::Page { bytes: if src == "doc" { &org } else { &other }, password: None, page: *page, rotate: *rotate },
        })
        .collect();
    let rep = check::verify_pages(&out, None, &want);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // a wrong plan is caught
    let mut wrong = want;
    wrong.swap(0, 3);
    assert!(!check::verify_pages(&out, None, &wrong).ok());
    // a page used twice is refused
    let main = pdf::open(&org, None).unwrap();
    let twice = vec![Entry::Page { src: "doc".into(), page: 0, rotate: 0 }, Entry::Page { src: "doc".into(), page: 0, rotate: 0 }];
    assert!(build(main, Default::default(), &twice).is_err());
}

#[test]
fn password_tools() {
    use pdfedit::security::{inspect, protect, unlock};
    let org = fixture("report.pdf");
    let locked = protect(&org, None, "s3cret", false, true, true).unwrap();
    let i = inspect(&locked, None);
    assert!(i.encrypted && i.needs_password, "{i:?}");
    let i = inspect(&locked, Some("s3cret"));
    assert_eq!(i.method.as_deref(), Some("AES-256"));
    assert!(i.restrictions.contains(&"print".to_string()), "{i:?}");
    assert!(check::verify_same_document(&org, None, &locked, Some("s3cret")).ok());
    assert!(unlock(&locked, Some("nope")).unwrap_err().contains("doesn't open"));
    assert!(unlock(&locked, None).unwrap_err().contains("needs its password"));
    let open = unlock(&locked, Some("s3cret")).unwrap();
    assert!(!inspect(&open, None).encrypted);
    let rep = check::verify_same_document(&org, None, &open, None);
    assert!(rep.ok(), "{:#?}", rep.checks);
}

#[test]
fn your_font_on_a_text_free_pdf() {
    // a PDF with a drawing and no text at all
    let mut doc = lopdf::Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content = doc.add_object(lopdf::Stream::new(lopdf::Dictionary::new(), b"0.5 g 50 50 50 50 re f".to_vec()));
    let mut page = lopdf::Dictionary::new();
    page.set("Type", lopdf::Object::Name(b"Page".to_vec()));
    page.set("Parent", lopdf::Object::Reference(pages_id));
    page.set("MediaBox", lopdf::Object::Array(vec![0.into(), 0.into(), 595.into(), 842.into()]));
    page.set("Contents", lopdf::Object::Reference(content));
    let pid = doc.add_object(page);
    let mut pages = lopdf::Dictionary::new();
    pages.set("Type", lopdf::Object::Name(b"Pages".to_vec()));
    pages.set("Kids", lopdf::Object::Array(vec![lopdf::Object::Reference(pid)]));
    pages.set("Count", lopdf::Object::Integer(1));
    doc.objects.insert(pages_id, lopdf::Object::Dictionary(pages));
    let mut cat = lopdf::Dictionary::new();
    cat.set("Type", lopdf::Object::Name(b"Catalog".to_vec()));
    cat.set("Pages", lopdf::Object::Reference(pages_id));
    let cid = doc.add_object(cat);
    doc.trailer.set("Root", lopdf::Object::Reference(cid));
    let org = pdf::save(&mut doc).unwrap();
    let mut doc = pdf::open(&org, None).unwrap();
    assert!(pdfedit::addtext::document_fonts(&doc).is_empty());
    let data = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf").unwrap();
    let key = pdfedit::addtext::embed_font(&mut doc, 0, &data).unwrap();
    let items = vec![pdfedit::addtext::NewText::plain(0, &key, 14.0, [0.0, 0.0, 0.4], 72.0, 300.0, "Hello Straße €")];
    let res = pdfedit::addtext::add_text(&mut doc, &items, &fonts());
    assert!(res[0].ok, "{res:?}");
    let bytes = pdf::save(&mut doc).unwrap();
    let add = vec![check::Added { page: 0, rect: res[0].rect.unwrap(), text: "Hello Straße €".into(), moved: false, old_rect: None }];
    let rep = check::verify_edits(&org, &bytes, None, &[], &add, &[], &Default::default());
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
}

fn gray_pages(bytes: &[u8]) -> Vec<(u32, u32, Vec<u8>)> {
    let pdf = hayro::hayro_syntax::Pdf::new(bytes.to_vec()).unwrap();
    pdf.pages()
        .iter()
        .map(|p| {
            let pix = hayro::render(
                p,
                &hayro::RenderCache::new(),
                &Default::default(),
                &hayro::RenderSettings { hinting: false, ..Default::default() },
                &hayro::PixmapSettings { x_scale: 2.0, y_scale: 2.0, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
            );
            (pix.width() as u32, pix.height() as u32, pix.data_as_u8_slice().to_vec())
        })
        .collect()
}

#[test]
fn every_line_replays_pixel_identically() {
    use pdfedit::relocate::Move;
    for f in ["report.pdf", "gs_report.pdf", "chrome.pdf"] {
        let org = fixture(f);
        let before = gray_pages(&org);
        let doc = pdf::open(&org, None).unwrap();
        let n = doc.get_pages().len();
        for page in 0..n {
            let doc = pdf::open(&org, None).unwrap();
            let lines = pdfedit::lines::page_lines(&doc, page).unwrap();
            // a line in a shared element is moved once, from its first page
            let moves: Vec<Move> = lines
                .iter()
                .filter(|l| !l.target.contains("XObject") || l.pages.first() == Some(&page))
                .map(|l| Move { line_id: l.id.clone(), old: l.text.clone(), page, x: l.origin[0], y: l.origin[1], size: None, color: None })
                .collect();
            let mut doc = pdf::open(&org, None).unwrap();
            let o = pdfedit::edit::run(&mut doc, &[], &moves, &[], &Options::default(), &fonts()).unwrap();
            let refused: Vec<_> = o.moves.iter().filter_map(|m| m.as_ref().err()).collect();
            assert!(o.errors.is_empty() && refused.is_empty(), "{f} p{}: {:?} {:?}", page + 1, o.errors, refused);
            let after = gray_pages(&pdf::save(&mut doc).unwrap());
            for (i, (a, b)) in before.iter().zip(&after).enumerate() {
                assert_eq!((a.0, a.1), (b.0, b.1));
                let diff = a.2.iter().zip(&b.2).filter(|(x, y)| (**x as i32 - **y as i32).abs() > 40).count();
                assert_eq!(diff, 0, "{f}: moving every line of page {} in place changed {diff} px on page {}", page + 1, i + 1);
            }
        }
    }
}

#[test]
fn an_instruction_other_readers_reject_is_caught() {
    let org = fixture("report.pdf");
    let mut doc = pdf::open(&org, None).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    let mut content = doc.get_page_content(page);
    content.extend_from_slice(b"\nq BT 0 Tr0 0 0 rg ET Q\n");
    doc.change_page_content(page, content).unwrap();
    let bad = pdf::save(&mut doc).unwrap();
    let rep = check::verify_edits(&org, &bad, None, &[], &[], &[], &Default::default());
    assert!(rep.checks.iter().any(|c| c.name == "structure" && c.details.iter().any(|d| d.contains("Tr0"))), "{:#?}", rep.checks);
}

#[test]
fn deleting_a_line_beside_kept_text_verifies() {
    // the checker joins text on one row into one line; deleting part of that row
    // must not report the rest as changed
    for (file, pick) in [("row_beside.pdf", "IBAN"), ("row_beside.pdf", "Account holder"), ("row_beside2.pdf", "IBAN"), ("row_beside2.pdf", "Account holder"), ("row_beside2.pdf", "Name"), ("row_beside3.pdf", "SECRET")] {
        let org = std::fs::read(format!("{}/tests/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut doc = pdf::open(&org, None).unwrap();
        let lines = pdfedit::lines::page_lines(&doc, 0).unwrap();
        let l = lines.iter().find(|l| l.text.starts_with(pick)).unwrap_or_else(|| panic!("{:?}", lines.iter().map(|l| &l.text).collect::<Vec<_>>()));
        eprintln!("{file}: deleting {:?} (lines {:?})", l.text, lines.iter().map(|l| &l.text).collect::<Vec<_>>());
        let e = pdfedit::replace::LineEdit { line_id: l.id.clone(), old: l.text.clone(), new: String::new() };
        let o = pdfedit::edit::run(&mut doc, &[e], &[], &[], &Options::default(), &fonts()).unwrap();
        assert!(o.errors.is_empty(), "{pick}: {:?}", o.errors);
        let bytes = pdf::save(&mut doc).unwrap();
        let rep = verify_outcome(&org, &bytes, &o);
        assert!(rep.ok(), "{file} {pick}: {:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
        // only the picked column went: the number in the other column is still there
        let after: Vec<String> = pdfedit::lines::page_lines(&pdf::open(&bytes, None).unwrap(), 0).unwrap().into_iter().map(|l| l.text).collect();
        if pick != "Account holder" || file != "row_beside.pdf" {
            assert!(after.iter().any(|t| t == "12345678"), "{file} {pick}: {after:?}");
        }
        assert!(!after.iter().any(|t| t.starts_with(pick)), "{file} {pick}: {after:?}");
    }
}

#[test]
fn a_change_beside_a_deleted_line_is_still_caught() {
    // delete the big text, and (without telling the checker) change the number next to it
    let org = std::fs::read(format!("{}/tests/row_beside3.pdf", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut doc = pdf::open(&org, None).unwrap();
    let lines = pdfedit::lines::page_lines(&doc, 0).unwrap();
    let del = lines.iter().find(|l| l.text.starts_with("SECRET")).unwrap();
    let num = lines.iter().find(|l| l.text == "12345678").unwrap();
    let edits = [
        pdfedit::replace::LineEdit { line_id: del.id.clone(), old: del.text.clone(), new: String::new() },
        pdfedit::replace::LineEdit { line_id: num.id.clone(), old: num.text.clone(), new: "52712321".into() },
    ];
    let mut o = pdfedit::edit::run(&mut doc, &edits, &[], &[], &Options::default(), &fonts()).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let bytes = pdf::save(&mut doc).unwrap();
    o.expected.retain(|e| e.old.starts_with("SECRET"));
    let rep = verify_outcome(&org, &bytes, &o);
    let text = rep.checks.iter().find(|c| c.name == "text").unwrap();
    assert!(!text.ok, "the changed number went unnoticed");
    assert!(text.details.iter().any(|d| d.contains("12345678")), "{:?}", text.details);
}

#[test]
fn a_column_moves_out_of_a_shared_row() {
    // the number is drawn by the same TJ as the IBAN text: move just the number
    use pdfedit::relocate::Move;
    let org = std::fs::read(format!("{}/tests/row_beside2.pdf", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut doc = pdf::open(&org, None).unwrap();
    let lines = pdfedit::lines::page_lines(&doc, 0).unwrap();
    let iban = lines.iter().find(|l| l.text.starts_with("IBAN")).unwrap().clone();
    let num = lines.iter().find(|l| l.text == "12345678" && (l.origin[1] - iban.origin[1]).abs() < 1.0).unwrap().clone();
    let mv = Move { line_id: num.id.clone(), old: num.text.clone(), page: 0, x: num.origin[0] + 30.0, y: num.origin[1] + 50.0, size: None, color: None };
    let o = pdfedit::edit::run(&mut doc, &[], &[mv], &[], &Options::default(), &fonts()).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let bytes = pdf::save(&mut doc).unwrap();
    let rep = verify_outcome(&org, &bytes, &o);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    let after = pdfedit::lines::page_lines(&pdf::open(&bytes, None).unwrap(), 0).unwrap();
    let iban2 = after.iter().find(|l| l.text == iban.text).expect("IBAN still there");
    assert!((iban2.origin[0] - iban.origin[0]).abs() < 0.01 && (iban2.origin[1] - iban.origin[1]).abs() < 0.01, "IBAN moved");
    assert!(after.iter().any(|l| l.text == "12345678" && (l.origin[0] - num.origin[0] - 30.0).abs() < 0.05 && (l.origin[1] - num.origin[1] - 50.0).abs() < 0.05), "{:?}", after.iter().map(|l| (&l.text, l.origin)).collect::<Vec<_>>());
}

#[test]
fn a_line_with_a_glyph_named_by_its_font_edits_and_verifies() {
    // "·" at code 1, named only by matching the installed Liberation Sans
    let mut mem = pdfedit::extend::MemFonts::default();
    mem.add(std::fs::read("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf").unwrap());
    let org = fixture("gs_report.pdf");
    let mut doc = pdf::open(&org, None).unwrap();
    let l = pdfedit::lines::page_lines(&doc, 0).unwrap().into_iter().find(|l| l.text.starts_with("Generated")).unwrap();
    assert!(l.text.contains('·'), "{:?}", l.text);
    let e = pdfedit::replace::LineEdit { line_id: l.id.clone(), old: l.text.clone(), new: l.text.replace("15/03/2024", "16/03/2024") };
    let o = pdfedit::edit::run(&mut doc, &[e], &[], &[], &Options::default(), &fonts()).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let bytes = pdf::save(&mut doc).unwrap();
    let rep = verify_outcome(&org, &bytes, &o);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    let after = pdfedit::lines::page_lines(&pdf::open(&bytes, None).unwrap(), 0).unwrap();
    assert!(after.iter().any(|x| x.text == l.text.replace("15/03/2024", "16/03/2024")), "{:?}", after.iter().map(|x| &x.text).collect::<Vec<_>>());
}

// ── nothing that was replaced or removed stays in the file ─────────────────

/// Three pages of plain text with a bookmark to each; `img`: a small picture on page 1.
fn three_pages(img: bool) -> Vec<u8> {
    use lopdf::{Dictionary, Object, Stream, dictionary};
    let mut doc = lopdf::Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let image = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2, "BitsPerComponent" => 8, "ColorSpace" => "DeviceGray" },
        vec![0x10, 0x60, 0xA0, 0xE0],
    ));
    let mut kids = Vec::new();
    for (i, text) in ["ALPHA public page", "SECRETBRAVO confidential page", "CHARLIE public page"].iter().enumerate() {
        let mut c = format!("BT /F1 14 Tf 72 700 Td ({text}) Tj ET\n");
        let mut res = dictionary! { "Font" => dictionary! { "F1" => font } };
        if img && i == 0 {
            c += "q 40 0 0 40 300 300 cm /Im1 Do Q\n";
            res.set("XObject", dictionary! { "Im1" => image });
        }
        let content = doc.add_object(Stream::new(Dictionary::new(), c.into_bytes()));
        kids.push(doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Contents" => content, "Resources" => res,
        }));
    }
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 3, "Kids" => kids.iter().map(|k| Object::Reference(*k)).collect::<Vec<_>>() }));
    let outline = doc.new_object_id();
    let items: Vec<lopdf::ObjectId> = (0..3).map(|_| doc.new_object_id()).collect();
    for (i, id) in items.iter().enumerate() {
        let mut d = dictionary! {
            "Title" => Object::string_literal(format!("Bookmark {}", i + 1)), "Parent" => outline,
            "Dest" => vec![Object::Reference(kids[i]), "Fit".into()],
        };
        if i > 0 {
            d.set("Prev", items[i - 1]);
        }
        if i < 2 {
            d.set("Next", items[i + 1]);
        }
        doc.objects.insert(*id, Object::Dictionary(d));
    }
    doc.objects.insert(outline, Object::Dictionary(dictionary! { "Type" => "Outlines", "First" => items[0], "Last" => items[2], "Count" => 3 }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id, "Outlines" => outline });
    doc.trailer.set("Root", cat);
    pdf::save(&mut doc).unwrap()
}

/// Does any object of the file hold `needle` (in a stream as decoded, or in its own text)?
fn holds(bytes: &[u8], needle: &str) -> bool {
    let doc = pdf::open(bytes, None).unwrap();
    let hex: String = needle.bytes().map(|b| format!("{b:02X}")).collect();
    let has = |d: &[u8]| {
        let up = d.to_ascii_uppercase();
        d.windows(needle.len()).any(|w| w == needle.as_bytes()) || up.windows(hex.len()).any(|w| w == hex.as_bytes())
    };
    doc.objects.values().any(|o| match o {
        lopdf::Object::Stream(s) => has(&pdf::decoded(s)),
        o => has(format!("{o:?}").as_bytes()),
    })
}

fn count_of(bytes: &[u8], subtype: &[u8]) -> usize {
    let doc = pdf::open(bytes, None).unwrap();
    doc.objects.values().filter(|o| matches!(o, lopdf::Object::Stream(s) if s.dict.get(b"Subtype").ok().and_then(|t| t.as_name().ok()) == Some(subtype))).count()
}

#[test]
fn replaced_text_is_gone_from_the_file() {
    let org = three_pages(false);
    assert!(holds(&org, "SECRETBRAVO"));
    let r = [Rule::new("SECRETBRAVO", "REDACTED", false, false, false).unwrap()];
    let mut doc = pdf::open(&org, None).unwrap();
    let o = replace_all(&mut doc, &r, &Options::default(), &pdfedit::replace::NoFonts);
    assert!(o.edits.len() == 1 && o.edits[0].success, "{o:?}");
    let out = pdf::save(&mut doc).unwrap();
    assert!(!holds(&out, "SECRETBRAVO"), "the old text is still inside the saved file");
    let rep = check::verify_replace(&org, &out, None, &r, &["REDACTED".into()]);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // a file that keeps the old page content as an unused object is caught
    let mut doc = pdf::open(&org, None).unwrap();
    replace_all(&mut doc, &r, &Options::default(), &pdfedit::replace::NoFonts);
    let mut kept = Vec::new();
    doc.save_to(&mut kept).unwrap();
    assert!(holds(&kept, "SECRETBRAVO"));
    let rep = check::verify_replace(&org, &kept, None, &r, &["REDACTED".into()]);
    assert!(rep.checks.iter().any(|c| c.name == "structure" && !c.ok), "{:#?}", rep.checks);
}

#[test]
fn removed_pages_leave_nothing_behind() {
    use pdfedit::pages::{Entry, build};
    let org = three_pages(false);
    let plan = [Entry::Page { src: "doc".into(), page: 0, rotate: 0 }, Entry::Page { src: "doc".into(), page: 2, rotate: 0 }];
    let out = build(pdf::open(&org, None).unwrap(), Default::default(), &plan).unwrap();
    assert!(!holds(&out, "SECRETBRAVO"), "the removed page's text is still inside the file");
    assert!(holds(&out, "ALPHA") && holds(&out, "CHARLIE"));
    assert!(!holds(&out, "Bookmark 2") && holds(&out, "Bookmark 1") && holds(&out, "Bookmark 3"), "bookmarks follow their pages");
    let want = [
        check::Planned::Page { bytes: &org, password: None, page: 0, rotate: 0 },
        check::Planned::Page { bytes: &org, password: None, page: 2, rotate: 0 },
    ];
    let rep = check::verify_pages(&out, None, &want);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
    // every bookmark gone: no empty bookmark list is left
    let one = build(pdf::open(&org, None).unwrap(), Default::default(), &plan[..1]).unwrap();
    assert!(!holds(&one, "SECRETBRAVO") && !holds(&one, "CHARLIE") && !holds(&one, "Bookmark 3"));
    // a result that only takes the page out of the list is caught
    let mut doc = pdf::open(&org, None).unwrap();
    let ids: Vec<lopdf::ObjectId> = doc.get_pages().into_values().collect();
    let root = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let rp = doc.get_dictionary_mut(root).unwrap();
    rp.set("Kids", vec![lopdf::Object::Reference(ids[0]), lopdf::Object::Reference(ids[2])]);
    rp.set("Count", 2);
    let lazy = pdf::save(&mut doc).unwrap();
    assert!(holds(&lazy, "SECRETBRAVO"));
    let rep = check::verify_pages(&lazy, None, &want);
    assert!(rep.checks.iter().any(|c| c.name == "structure" && !c.ok), "{:#?}", rep.checks);
}

#[test]
fn a_deleted_image_leaves_the_file() {
    let org = three_pages(true);
    assert_eq!(count_of(&org, b"Image"), 1);
    let mut doc = pdf::open(&org, None).unwrap();
    let imgs = pdfedit::graphics::page_images(&doc, 0).unwrap();
    assert_eq!(imgs.len(), 1);
    let ops = [pdfedit::graphics::ImageOp { id: imgs[0].id.clone(), action: pdfedit::graphics::ImageAction::Delete }];
    let o = pdfedit::edit::run_all(&mut doc, &[], &[], &[], &ops, &[], &Options::default(), &pdfedit::replace::NoFonts).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let out = pdf::save(&mut doc).unwrap();
    assert_eq!(count_of(&out, b"Image"), 0, "the deleted picture is still inside the file");
    let rep = check::verify_edits(&org, &out, None, &[], &[], &o.regions, &o.image_delta);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
}

#[test]
fn a_page_tree_that_points_back_at_itself_is_read() {
    let org = three_pages(false);
    let mut doc = pdf::open(&org, None).unwrap();
    let root = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    doc.get_dictionary_mut(root).unwrap().set("Parent", root);
    let mut looped = Vec::new();
    doc.save_to(&mut looped).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let doc = pdf::open(&looped, None).unwrap();
        let n = pdfedit::lines::page_lines(&doc, 1).map(|l| l.len()).unwrap_or(0);
        let _ = tx.send(n);
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(20)).expect("reading the page never finished"), 1);
}

#[test]
fn fields_and_tags_of_removed_pages_go_with_them() {
    use lopdf::{Object, Stream, dictionary};
    use pdfedit::pages::{Entry, build};
    let mut doc = pdf::open(&three_pages(false), None).unwrap();
    let pages: Vec<lopdf::ObjectId> = doc.get_pages().into_values().collect();
    // a filled form field on page 2: its value, and the drawing of that value
    let ap = doc.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 200.into(), 20.into()] }, b"BT /F1 10 Tf 2 5 Td (SECRETFIELD) Tj ET".to_vec()));
    let field = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("name"), "V" => Object::string_literal("SECRETFIELD"),
        "Rect" => vec![72.into(), 600.into(), 272.into(), 620.into()], "P" => pages[1], "AP" => dictionary! { "N" => ap },
    });
    doc.get_dictionary_mut(pages[1]).unwrap().set("Annots", vec![Object::Reference(field)]);
    // a tag for page 2 carrying its text again, and one for page 1
    let root = doc.new_object_id();
    let tag2 = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "P", "P" => root, "Pg" => pages[1], "Alt" => Object::string_literal("SECRETALT"), "K" => 0 });
    let tag1 = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "P", "P" => root, "Pg" => pages[0], "Alt" => Object::string_literal("KEPTALT"), "K" => 0 });
    // tags that don't name their page: one takes it from the tag above, one from its piece of content
    let sect = doc.new_object_id();
    let child = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Span", "P" => sect, "ActualText" => Object::string_literal("SECRETCHILD"), "K" => 1 });
    doc.objects.insert(sect, Object::Dictionary(dictionary! { "Type" => "StructElem", "S" => "Sect", "P" => root, "Pg" => pages[1], "K" => vec![Object::Reference(child)] }));
    let piece = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Figure", "P" => root, "Alt" => Object::string_literal("SECRETPIECE"),
        "K" => dictionary! { "Type" => "MCR", "Pg" => pages[1], "MCID" => 2 } });
    // tags the tree itself doesn't lead to: only the list of tags per page does
    let lost_top = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Sect", "Pg" => pages[1] });
    let lost = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Span", "P" => lost_top, "ActualText" => Object::string_literal("SECRETLOST"), "K" => 3 });
    // one tag under two entries (a damaged tree): judged once, the same both times
    let twice = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Span", "Pg" => pages[1], "Alt" => Object::string_literal("SECRETTWICE"), "K" => 4 });
    let holder = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "Div", "P" => root, "K" => vec![Object::Reference(twice), Object::Reference(twice)] });
    // the list of tags per page reaches them all, whatever the tree says
    let parents = doc.add_object(dictionary! { "Nums" => vec![0.into(), Object::Array(vec![Object::Reference(tag1)]), 1.into(), Object::Array(vec![Object::Reference(tag2), Object::Reference(child), Object::Reference(piece), Object::Reference(lost), Object::Reference(twice)])] });
    doc.objects.insert(root, Object::Dictionary(dictionary! { "Type" => "StructTreeRoot", "ParentTree" => parents,
        "K" => vec![Object::Reference(tag1), Object::Reference(tag2), Object::Reference(sect), Object::Reference(piece), Object::Reference(holder)] }));
    // a bookmark whose destination refers to itself must not stop the tool
    let knot = doc.new_object_id();
    doc.objects.insert(knot, Object::Dictionary(dictionary! { "D" => knot }));
    let cat = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let c = doc.get_dictionary_mut(cat).unwrap();
    c.set("AcroForm", dictionary! { "Fields" => vec![Object::Reference(field)] });
    c.set("StructTreeRoot", root);
    c.set("OpenAction", knot);
    let org = pdf::save(&mut doc).unwrap();
    assert!(holds(&org, "SECRETFIELD") && holds(&org, "SECRETALT") && holds(&org, "SECRETCHILD") && holds(&org, "SECRETPIECE"));
    let plan = [Entry::Page { src: "doc".into(), page: 0, rotate: 0 }, Entry::Page { src: "doc".into(), page: 2, rotate: 0 }];
    let out = build(pdf::open(&org, None).unwrap(), Default::default(), &plan).unwrap();
    for gone in ["SECRETBRAVO", "SECRETFIELD", "SECRETALT", "SECRETCHILD", "SECRETPIECE", "SECRETLOST", "SECRETTWICE"] {
        assert!(!holds(&out, gone), "{gone} is still inside the file");
    }
    assert!(holds(&out, "KEPTALT") && holds(&out, "ALPHA"));
    let want = [
        check::Planned::Page { bytes: &org, password: None, page: 0, rotate: 0 },
        check::Planned::Page { bytes: &org, password: None, page: 2, rotate: 0 },
    ];
    let rep = check::verify_pages(&out, None, &want);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
}

#[test]
fn a_deleted_image_leaves_a_list_other_elements_borrow() {
    use lopdf::{Object, Stream, dictionary};
    let mut doc = pdf::open(&three_pages(true), None).unwrap();
    let page = *doc.get_pages().get(&1).unwrap();
    // an element without a picture list of its own, drawing only a grey box
    let form = doc.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 50.into(), 50.into()] }, b"0.5 g 0 0 20 20 re f".to_vec()));
    let res = doc.get_dictionary(page).unwrap().get(b"Resources").unwrap().as_dict().unwrap().clone();
    let mut x = res.get(b"XObject").unwrap().as_dict().unwrap().clone();
    x.set("Fm1", form);
    let mut res = res;
    res.set("XObject", Object::Dictionary(x));
    doc.get_dictionary_mut(page).unwrap().set("Resources", Object::Dictionary(res));
    let mut content = doc.get_page_content(page);
    content.extend_from_slice(b"\nq 1 0 0 1 100 100 cm /Fm1 Do Q\n");
    doc.change_page_content(page, content).unwrap();
    let org = pdf::save(&mut doc).unwrap();
    let mut doc = pdf::open(&org, None).unwrap();
    let imgs = pdfedit::graphics::page_images(&doc, 0).unwrap();
    let ops = [pdfedit::graphics::ImageOp { id: imgs[0].id.clone(), action: pdfedit::graphics::ImageAction::Delete }];
    let o = pdfedit::edit::run_all(&mut doc, &[], &[], &[], &ops, &[], &Options::default(), &pdfedit::replace::NoFonts).unwrap();
    assert!(o.errors.is_empty(), "{:?}", o.errors);
    let out = pdf::save(&mut doc).unwrap();
    assert_eq!(count_of(&out, b"Image"), 0, "the deleted picture is still inside the file");
    let rep = check::verify_edits(&org, &out, None, &[], &[], &o.regions, &o.image_delta);
    assert!(rep.ok(), "{:#?}", rep.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>());
}
