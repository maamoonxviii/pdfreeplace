//! Tests over the sample PDFs in tests/fixtures (synthetic documents from three producers).
use crate::interp::{FontCache, IDENTITY, interpret};
use crate::{pdf, targets};

pub fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

pub fn target_text(name: &str) -> Vec<(String, String)> {
    let doc = pdf::open(&fixture(name), None).unwrap();
    let mut cache = FontCache::default();
    targets::targets(&doc)
        .into_iter()
        .map(|t| {
            let ops = t.operations(&doc).unwrap();
            let it = interpret(&doc, &ops, t.resources.as_ref(), &mut cache, IDENTITY);
            (t.label.clone(), it.glyphs.iter().map(|g| g.text.as_str()).collect::<String>())
        })
        .collect()
}

#[test]
fn reads_every_fixture() {
    for (f, want) in [
        ("report.pdf", &["Quarterly Inventory Report 2024", "Statement date 30 June 2024"][..]),
        ("gs_report.pdf", &["Quarterly Inventory Report 2024", "Statement date 30 June 2024"]),
        ("chrome.pdf", &["Project Timeline 2024", "issued 02/01/2024", "Total 2024"]),
    ] {
        let t = target_text(f);
        let all: String = t.iter().map(|(_, s)| s.as_str()).collect();
        for w in want {
            assert!(all.contains(w), "{f}: {w:?} not in {all:.300}");
        }
        assert!(!all.contains('\u{FFFD}'), "{f}: unreadable glyphs in {all}");

    }
}

pub fn replaced(name: &str, rules: &[crate::rules::Rule], opts: crate::replace::Options) -> (Vec<u8>, crate::replace::Outcome) {
    let mut doc = pdf::open(&fixture(name), None).unwrap();
    let out = crate::replace::replace_all(&mut doc, rules, &opts, &crate::replace::NoFonts);
    (pdf::save(&mut doc).unwrap(), out)
}

fn texts(bytes: &[u8]) -> String {
    let doc = pdf::open(bytes, None).unwrap();
    let mut cache = FontCache::default();
    targets::targets(&doc)
        .into_iter()
        .map(|t| {
            let ops = t.operations(&doc).unwrap();
            let it = interpret(&doc, &ops, t.resources.as_ref(), &mut cache, IDENTITY);
            it.glyphs.iter().map(|g| g.text.as_str()).collect::<String>() + "\n"
        })
        .collect()
}

#[test]
fn year_swap_same_length() {
    let rule = crate::rules::Rule::new("2024", "2042", false, false, false).unwrap();
    for f in ["report.pdf", "gs_report.pdf", "chrome.pdf"] {
        let (out, outcome) = replaced(f, std::slice::from_ref(&rule), Default::default());
        let failed: Vec<_> = outcome.edits.iter().filter(|e| !e.success).collect();
        assert!(failed.is_empty(), "{f}: {failed:#?}");
        assert!(!outcome.edits.is_empty());
        let t = texts(&out);
        assert!(!t.contains("2024"), "{f}: {t}");
        assert!(t.contains("2042"), "{f}");
    }
}

#[test]
fn lines_and_line_edits() {
    let mut doc = pdf::open(&fixture("report.pdf"), None).unwrap();
    let lines = crate::lines::page_lines(&doc, 0).unwrap();
    let l = lines.iter().find(|l| l.text.starts_with("Printed in")).expect("the line");
    assert!(l.rect[0] > 0.0 && l.rect[2] > l.rect[0] && l.size > 5.0, "{l:?}");
    // a shared stamp is listed on every page drawing it
    let p3 = crate::lines::page_lines(&doc, 2).unwrap();
    let stamp = p3.iter().find(|l| l.target.contains("XObject")).expect("stamp line");
    assert!(stamp.pages.len() >= 1);
    // the rotated page's lines are in view space
    let p2 = crate::lines::page_lines(&doc, 1).unwrap();
    assert!(p2.iter().all(|l| l.dir[1].abs() > 0.9), "{:?}", p2.iter().map(|l| l.dir).collect::<Vec<_>>());
    let e = crate::replace::LineEdit { line_id: l.id.clone(), old: l.text.clone(), new: l.text.replace("2024", "2031") };
    let out = crate::replace::edit_lines(&mut doc, &[e.clone()], &Default::default(), &crate::replace::NoFonts).unwrap();
    assert!(out.iter().all(|e| e.success), "{out:?}");
    let again = crate::replace::edit_lines(&mut doc, &[e], &Default::default(), &crate::replace::NoFonts);
    assert!(matches!(again, Err(crate::replace::EditError::Stale(_))));
}

#[test]
fn opens_files_locked_with_the_encryption_dictionary_inline() {
    // MuPDF writes /Encrypt straight into the trailer; lopdf alone can't open that
    let b = fixture("mupdf_locked.pdf");
    assert_eq!(pdf::open(&b, None).err(), Some(pdf::OpenError::NeedsPassword));
    assert_eq!(pdf::open(&b, Some("nope")).err(), Some(pdf::OpenError::WrongPassword));
    for pw in ["test123", "own456"] {
        let mut d = pdf::open(&b, Some(pw)).expect("opens with its password");
        assert!(d.encryption_state.is_some());
        assert_eq!(d.get_pages().len(), 4);
        assert!(texts_of(&d).contains("Quarterly Inventory Report"));
        // saved locked again, and still opens with the user password
        let saved = pdf::save(&mut d).unwrap();
        assert_eq!(pdf::open(&saved, None).err(), Some(pdf::OpenError::NeedsPassword));
        assert!(pdf::open(&saved, Some("test123")).is_ok());
    }
    let open = crate::security::unlock(&b, Some("test123")).unwrap();
    let d = pdf::open(&open, None).unwrap();
    assert!(d.encryption_state.is_none() && texts_of(&d).contains("Quarterly Inventory Report"));
}

fn texts_of(d: &lopdf::Document) -> String {
    let mut out = String::new();
    for (n, _) in d.get_pages() {
        out += &d.extract_text(&[n]).unwrap_or_default();
    }
    out
}

#[test]
fn columns_on_one_row_are_separate_lines() {
    let dir = format!("{}/../check/tests", env!("CARGO_MANIFEST_DIR"));
    for (file, want) in [
        ("row_beside.pdf", vec!["Account holder: Jane Example", "IBAN SE12 3456 7890", "12345678", "Reference 12345678 stays"]),
        // a wide gap inside one TJ array, and a Td jump inside one text object
        ("row_beside2.pdf", vec!["IBAN SE12 3456 7890", "12345678", "Account holder: Jane", "12345678", "NameJane", "12345678", "Reference stays"]),
    ] {
        let doc = pdf::open(&std::fs::read(format!("{dir}/{file}")).unwrap(), None).unwrap();
        let got: Vec<String> = crate::lines::page_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
        assert_eq!(got, want, "{file}");
    }
}

#[test]
fn an_unnamed_glyph_is_named_by_the_same_font() {
    // Ghostscript put "·" at code 1 with no name for it anywhere in the PDF
    let line = |doc: &lopdf::Document| crate::lines::page_lines(doc, 0).unwrap().into_iter().map(|l| l.text).find(|t| t.starts_with("Generated")).unwrap();
    let doc = pdf::open(&fixture("gs_report.pdf"), None).unwrap();
    assert!(line(&doc).contains('\u{1}'), "{:?}", line(&doc));
    // with the same font on this device, the glyph's outline says which character it is
    let mut fonts = crate::extend::MemFonts::default();
    fonts.add(std::fs::read("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf").expect("Liberation Sans"));
    let doc = pdf::open(&fixture("gs_report.pdf"), None).unwrap();
    let t = line(&doc);
    assert!(t.contains('·') && !t.contains('\u{1}'), "{t:?}");
}
