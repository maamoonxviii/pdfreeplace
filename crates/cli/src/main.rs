//! pdfreeplace replace IN OUT --rule FIND=REPLACE [--rule …] [--whole-word] [--ignore-case]
//!     [--regex] [--fit flow|keep|squeeze] [--align left|center|right] [--password PW] [--no-metadata]
//! Prints a JSON report.
use std::process::ExitCode;

use pdfedit::replace::{Fit, Options, replace_all};
use pdfedit::{pdf, rules::Rule};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("lines") && args.len() >= 3 {
        let doc = pdf::open(&std::fs::read(&args[1]).expect("input"), args.get(3).map(String::as_str)).expect("opens");
        let page: usize = args[2].parse().expect("page");
        let ls = pdfedit::lines::page_lines(&doc, page).expect("page exists");
        let v: Vec<_> = ls.iter().map(|l| serde_json::json!({"id": l.id, "text": l.text, "rect": l.rect, "font": l.font,
            "size": l.size, "color": l.color, "pages": l.pages, "origin": l.origin, "dir": l.dir})).collect();
        println!("{}", serde_json::Value::Array(v));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("fonts") && args.len() >= 2 {
        let doc = pdf::open(&std::fs::read(&args[1]).expect("input"), None).expect("opens");
        let v: Vec<_> = pdfedit::addtext::document_fonts(&doc)
            .into_iter()
            .map(|f| serde_json::json!({"key": f.key, "name": f.name, "kind": f.kind, "embedded": f.embedded, "usable": f.usable, "reason": f.reason, "pages": f.pages}))
            .collect();
        println!("{}", serde_json::Value::Array(v));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("edit") && args.len() >= 4 {
        // edit IN OUT JOB.json  {"edits":[{line_id,old,new}],"moves":[{line_id,old,page,x,y,size?,color?}],"added":[{page,font_key,size,color,x,y,text}]}
        let bytes = std::fs::read(&args[1]).expect("input");
        let job: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&args[3]).expect("job")).expect("json");
        let pw = job.get("password").and_then(|v| v.as_str()).map(String::from);
        let mut doc = match pdf::open(&bytes, pw.as_deref()) {
            Ok(d) => d,
            Err(e) => {
                println!("{}", serde_json::json!({"status": "error", "errors": [e.to_string()]}));
                return ExitCode::from(1);
            }
        };
        let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let f = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_f64());
        let c3 = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_array()).map(|a| [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap()]);
        let list = |k: &str| job.get(k).and_then(|x| x.as_array()).cloned().unwrap_or_default();
        let edits: Vec<pdfedit::replace::LineEdit> = list("edits").iter().map(|e| pdfedit::replace::LineEdit { line_id: s(e, "line_id"), old: s(e, "old"), new: s(e, "new") }).collect();
        let moves: Vec<pdfedit::relocate::Move> = list("moves")
            .iter()
            .map(|m| pdfedit::relocate::Move { line_id: s(m, "line_id"), old: s(m, "old"), page: f(m, "page").unwrap_or(0.0) as usize, x: f(m, "x").unwrap(), y: f(m, "y").unwrap(), size: f(m, "size"), color: c3(m, "color") })
            .collect();
        let added: Vec<pdfedit::addtext::NewText> = list("added")
            .iter()
            .map(|a| pdfedit::addtext::NewText::plain(f(a, "page").unwrap_or(0.0) as usize, &s(a, "font_key"), f(a, "size").unwrap_or(12.0), c3(a, "color").unwrap_or([0.0; 3]), f(a, "x").unwrap(), f(a, "y").unwrap(), &s(a, "text")))
            .collect();
        let mut dirs: Vec<std::path::PathBuf> = vec!["/usr/share/fonts".into()];
        if let Ok(lib) = std::env::var("PDFREEPLACE_FONT_LIBRARY") {
            dirs = vec![lib.into()];
        }
        let fonts = pdfedit::extend::DirFonts::new(dirs);
        let o = match pdfedit::edit::run(&mut doc, &edits, &moves, &added, &Options::default(), &fonts) {
            Ok(o) => o,
            Err(e) => {
                println!("{}", serde_json::json!({"status": "error", "errors": [e.to_string()], "stale": matches!(e, pdfedit::replace::EditError::Stale(_))}));
                return ExitCode::from(1);
            }
        };
        let added_json: Vec<_> = o.added.iter().map(|a| serde_json::json!({"ok": a.ok, "rect": a.rect, "error": a.error, "warnings": a.warnings})).collect();
        if !o.errors.is_empty() {
            println!("{}", serde_json::json!({"status": "error", "errors": o.errors, "added": added_json}));
            return ExitCode::from(1);
        }
        let out = pdf::save(&mut doc).expect("saved");
        let exp: Vec<check::Expected> = o.expected.iter().map(|e| check::Expected { page: e.page, rect: e.rect, old: e.old.clone(), new: e.new.clone() }).collect();
        let add: Vec<check::Added> = o.expect_added.iter().map(|e| check::Added { page: e.page, rect: e.rect, text: e.text.clone(), moved: e.moved, old_rect: None }).collect();
        let v = check::verify_edits(&bytes, &out, pw.as_deref(), &exp, &add, &o.regions, &o.image_delta);
        let checks: Vec<_> = v.checks.iter().map(|c| serde_json::json!({"check": c.name, "ok": c.ok, "details": c.details})).collect();
        let status = if v.ok() {
            std::fs::write(&args[2], out).expect("writable");
            "ok"
        } else {
            "failed"
        };
        let edits_json: Vec<_> = o.edits.iter().map(|e| serde_json::json!({"success": e.success, "font_action": e.font_action, "warnings": e.warnings})).collect();
        println!("{}", serde_json::json!({"status": status, "verification": checks, "added": added_json, "edits": edits_json}));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("paragraphs") && args.len() >= 3 {
        let doc = pdf::open(&std::fs::read(&args[1]).expect("input"), None).expect("opens");
        let v: Vec<_> = pdfedit::paragraphs::paragraphs(&doc, args[2].parse().expect("page"))
            .expect("page exists")
            .into_iter()
            .map(|p| serde_json::json!({"id": p.id, "text": p.text, "rect": p.rect, "lines": p.lines, "align": p.align, "size": p.size}))
            .collect();
        println!("{}", serde_json::Value::Array(v));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) == Some("paragraph") && args.len() >= 6 {
        // paragraph IN OUT PARA_ID OLD NEW
        let bytes = std::fs::read(&args[1]).expect("input");
        let mut doc = pdf::open(&bytes, None).expect("opens");
        let fonts = pdfedit::extend::DirFonts::new(vec!["/usr/share/fonts".into()]);
        let page: usize = args[3].split('|').nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
        let para = pdfedit::paragraphs::paragraphs(&doc, page).ok().and_then(|v| v.into_iter().find(|p| p.id == args[3]));
        let r = pdfedit::paragraphs::rewrap(&mut doc, &args[3], &args[4], &args[5], &fonts);
        let (status, errors, checks) = match (r, para) {
            (Ok(r), Some(para)) => {
                let out = pdf::save(&mut doc).expect("saved");
                let exp: Vec<check::Expected> = r.old_lines.iter().map(|(p, rect, t)| check::Expected { page: *p, rect: *rect, old: t.clone(), new: String::new() }).collect();
                let add = vec![check::Added { page, rect: r.region, text: args[5].clone(), moved: false, old_rect: Some(para.rect) }];
                let v = check::verify_edits(&bytes, &out, None, &exp, &add, &[], &Default::default());
                let checks: Vec<_> = v.checks.iter().map(|c| serde_json::json!({"check": c.name, "ok": c.ok, "details": c.details})).collect();
                if v.ok() {
                    std::fs::write(&args[2], out).expect("writable");
                    ("ok", vec![], checks)
                } else {
                    ("failed", vec![], checks)
                }
            }
            (Err(e), _) => ("error", vec![e], vec![]),
            (Ok(_), None) => ("error", vec!["stale".to_string()], vec![]),
        };
        println!("{}", serde_json::json!({"status": status, "errors": errors, "verification": checks}));
        return ExitCode::SUCCESS;
    }
    if args.first().map(String::as_str) != Some("replace") || args.len() < 3 {
        eprintln!("usage: pdfreeplace replace IN OUT --rule FIND=REPLACE …");
        return ExitCode::from(2);
    }
    let (src, dst) = (&args[1], &args[2]);
    let (mut pairs, mut ww, mut ic, mut rx, mut pw, mut opts) = (Vec::new(), false, false, false, None, Options::default());
    let mut strict = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--rule" => {
                pairs.push(args[i + 1].clone());
                i += 1;
            }
            "--whole-word" => ww = true,
            "--ignore-case" => ic = true,
            "--regex" => rx = true,
            "--no-metadata" => opts.metadata = false,
            "--strict" => strict = true,
            "--password" => {
                pw = Some(args[i + 1].clone());
                i += 1;
            }
            "--fit" => {
                opts.fit = match args[i + 1].as_str() {
                    "keep" => Fit::Keep,
                    "squeeze" => Fit::Squeeze,
                    _ => Fit::Flow,
                };
                i += 1;
            }
            "--align" => {
                opts.align = match args[i + 1].as_str() {
                    "right" => 1.0,
                    "center" => 0.5,
                    _ => 0.0,
                };
                i += 1;
            }
            a => {
                eprintln!("unknown option {a}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let mut rules = Vec::new();
    for p in pairs {
        let (f, r) = split_pair(&p);
        match Rule::new(&f, &r, rx, ww, ic) {
            Ok(r) => rules.push(r),
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        }
    }
    if std::fs::canonicalize(src).ok() == std::fs::canonicalize(dst).ok() {
        eprintln!("the output must not be the input");
        return ExitCode::from(2);
    }
    let bytes = std::fs::read(src).expect("input readable");
    let mut doc = match pdf::open(&bytes, pw.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            println!("{}", serde_json::json!({"status": "error", "errors": [e.to_string()], "edits": [], "verification": []}));
            return ExitCode::from(1);
        }
    };
    let mut dirs: Vec<std::path::PathBuf> = std::env::var("PDFREEPLACE_FONT_DIRS")
        .map(|v| v.split(':').filter(|s| !s.is_empty()).map(Into::into).collect())
        .unwrap_or_else(|_| vec!["/usr/share/fonts".into()]);
    if let Ok(lib) = std::env::var("PDFREEPLACE_FONT_LIBRARY") {
        dirs.push(lib.into());
    }
    let fonts = pdfedit::extend::DirFonts::new(dirs);
    let out = replace_all(&mut doc, &rules, &opts, &fonts);
    let data = pdf::save(&mut doc).expect("saved");
    let edits: Vec<_> = out
        .edits
        .iter()
        .map(|e| {
            serde_json::json!({"target": e.target, "page": e.page, "rule": e.rule, "old": e.old, "new": e.new,
                "success": e.success, "font_action": e.font_action, "warnings": e.warnings, "bbox": e.bbox,
                "width_change": e.width_change})
        })
        .collect();
    let new_strings: Vec<String> = out.edits.iter().filter(|e| e.success).map(|e| e.new.clone()).collect();
    let applied: Vec<Rule> = rules.clone();
    let report = check::verify_replace(&bytes, &data, pw.as_deref(), &applied, &new_strings);
    let checks: Vec<_> = report.checks.iter().map(|c| serde_json::json!({"check": c.name, "ok": c.ok, "details": c.details})).collect();
    let meta: Vec<_> = out.metadata.iter().map(|(w, o, n)| serde_json::json!({"where": w, "old": o, "new": n})).collect();
    let mut errors: Vec<String> = out.edits.iter().filter(|e| !e.success).map(|e| format!("{}: {:?} -> {:?}: {}", e.target, e.old, e.new, e.warnings.join("; "))).collect();
    errors.extend(out.errors.iter().cloned());
    if strict && out.edits.iter().any(|e| e.width_change.abs() > 0.01 && opts.fit == Fit::Squeeze) {
        errors.push("strict: text was squeezed to fit".into());
    }
    let mut hints = Vec::new();
    let status = if !out.errors.is_empty() {
        "failed"
    } else if out.edits.is_empty() && out.metadata.is_empty() {
        if !has_text(&bytes, pw.as_deref()) {
            hints.push("the pages contain only images (a scan?): there is no text to change".to_string());
        }
        "no-match"
    } else if errors.is_empty() && report.ok() {
        std::fs::write(dst, &data).expect("output writable");
        "ok"
    } else {
        "failed"
    };
    println!("{}", serde_json::json!({"status": status, "edits": edits, "metadata": meta, "verification": checks,
        "ok": status == "ok", "errors": errors, "hints": hints}));
    match status {
        "ok" => ExitCode::SUCCESS,
        "no-match" => ExitCode::from(3),
        _ => ExitCode::from(4),
    }
}

fn has_text(bytes: &[u8], pw: Option<&str>) -> bool {
    let Ok(pdf) = check::extract::open(bytes, pw) else { return false };
    check::extract::pages(&pdf).iter().any(|p| !p.glyphs.is_empty())
}

/// FIND=REPLACE, with \= for a literal '=' in FIND.
fn split_pair(s: &str) -> (String, String) {
    let b = s.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'=' && (i == 0 || b[i - 1] != b'\\') {
            return (s[..i].replace("\\=", "="), s[i + 1..].replace("\\=", "="));
        }
    }
    (s.to_string(), String::new())
}
