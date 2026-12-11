//! The engine's state and its answers, independent of the browser (tested natively).
use std::collections::HashMap;

use pdfedit::extend::MemFonts;
use pdfedit::replace::{Fit, Options};
use protocol::{CheckInfo, EditInfo, PageInfo, ReplaceReport, Request, Response, Status};
use render::{Document, OpenError};

/// The largest PDF opened: each open file is held a few times over (as read,
/// as drawn, as saved), and a browser tab has only so much memory.
pub const MAX_FILE: usize = 300 << 20;

struct Doc {
    bytes: Vec<u8>,
    password: Option<String>,
    view: Document,
}

#[derive(Default)]
pub struct Engine {
    docs: HashMap<u32, Doc>,
    next: u32,
    fonts: MemFonts,
}

fn pages(view: &Document) -> Vec<PageInfo> {
    view.page_sizes().into_iter().map(|(width, height)| PageInfo { width, height }).collect()
}

impl Engine {
    pub fn handle(&mut self, req: Request) -> Response {
        match req {
            Request::Open { bytes, .. } if bytes.len() > MAX_FILE => {
                Response::Error(format!("This file is larger than {} MB, more than a browser tab can work on.", MAX_FILE >> 20))
            }
            Request::Open { name, bytes, password } => match Document::open(bytes.clone(), password.as_deref()) {
                Ok(view) => {
                    let pages = pages(&view);
                    let doc = self.add(bytes, password, view);
                    Response::Opened { doc, name, pages }
                }
                Err(OpenError::NeedsPassword) => Response::NeedsPassword { wrong: false },
                Err(OpenError::WrongPassword) => Response::NeedsPassword { wrong: true },
                Err(OpenError::Unsupported) => {
                    Response::Error("This PDF is locked with a kind of encryption that can't be opened here.".into())
                }
                Err(OpenError::NotAPdf) => Response::Error("This file isn't a PDF, or it is damaged.".into()),
            },
            Request::Render { doc, page, scale } => match self.docs.get(&doc).and_then(|d| d.view.render(page as usize, scale)) {
                Some(bm) => Response::Rendered { width: bm.width, height: bm.height, rgba: bm.rgba },
                None => Response::Error("That page isn't open any more.".into()),
            },
            Request::Close { doc } => {
                self.docs.remove(&doc);
                Response::Done
            }
            Request::Replace { doc, rules, fit, align, metadata, strict } => self.replace(doc, rules, fit, align, metadata, strict),
            Request::Changes { before, after, page } => {
                let (Some(a), Some(b)) = (self.docs.get(&before), self.docs.get(&after)) else {
                    return Response::Error("That file isn't open any more.".into());
                };
                match check::changes::page_changes(&a.bytes, &b.bytes, page as usize, a.password.as_deref()) {
                    Ok(c) => Response::Changes(protocol::ChangeBoxes { added: c.added, removed: c.removed, other: c.other }),
                    Err(e) => Response::Error(e),
                }
            }
            Request::Bytes { doc } => match self.docs.get(&doc) {
                Some(d) => Response::Bytes(d.bytes.clone()),
                None => Response::Error("That file isn't open any more.".into()),
            },
            Request::AddFonts { fonts } => {
                for f in fonts {
                    self.fonts.add(f);
                }
                Response::Fonts(self.font_list())
            }
            Request::ListFonts => Response::Fonts(self.font_list()),
            Request::Lines { doc, page } => {
                let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
                let pdf = match pdfedit::pdf::open(&d.bytes, d.password.as_deref()) {
                    Ok(p) => p,
                    Err(e) => return Response::Error(e.to_string()),
                };
                match pdfedit::lines::page_lines(&pdf, page as usize) {
                    Ok(ls) => Response::Lines(
                        ls.into_iter()
                            .map(|l| protocol::LineInfo {
                                id: l.id,
                                text: l.text,
                                rect: l.rect,
                                font: l.font,
                                font_key: l.font_key,
                                size: l.size,
                                color: l.color,
                                origin: l.origin,
                                dir: l.dir,
                                pages: l.pages.len() as u32,
                            })
                            .collect(),
                    ),
                    Err(e) => Response::Error(e),
                }
            }
            Request::DocFonts { doc } => {
                let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
                match pdfedit::pdf::open(&d.bytes, d.password.as_deref()) {
                    Ok(pdf) => Response::DocFonts(
                        pdfedit::addtext::document_fonts(&pdf)
                            .into_iter()
                            .map(|f| protocol::DocFontInfo { key: f.key, name: f.name, usable: f.usable, reason: f.reason })
                            .collect(),
                    ),
                    Err(e) => Response::Error(e.to_string()),
                }
            }
            Request::Save { doc, edits, moves, added, images, items } => self.save(doc, edits, moves, added, images, items),
            Request::Paragraphs { doc, page } => {
                let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
                match pdfedit::pdf::open(&d.bytes, d.password.as_deref()).map_err(|e| e.to_string()).and_then(|p| pdfedit::paragraphs::paragraphs(&p, page as usize)) {
                    Ok(v) => Response::Paragraphs(v.into_iter().map(|p| protocol::ParaInfo { id: p.id, text: p.text, rect: p.rect, lines: p.lines as u32, align: p.align }).collect()),
                    Err(e) => Response::Error(e),
                }
            }
            Request::SaveParagraph { doc, para_id, old, new } => self.save_paragraph(doc, para_id, old, new),
            Request::Pages { doc, plan, sources } => self.pages(doc, plan, sources),
            Request::Extract { doc, pages } => {
                let plan: Vec<protocol::PlanEntry> = pages.into_iter().map(|p| protocol::PlanEntry::Page { src: "doc".into(), page: p, rotate: 0 }).collect();
                match self.pages(doc, plan, vec![]) {
                    Response::Saved(r) if r.ok => {
                        let out = r.out.unwrap();
                        let bytes = self.docs.remove(&out).map(|d| d.bytes).unwrap_or_default();
                        Response::Bytes(bytes)
                    }
                    Response::Saved(r) => Response::Error(r.errors.first().cloned().unwrap_or_else(|| "the pages couldn't be taken out".into())),
                    other => other,
                }
            }
            Request::Inspect { bytes, password } => {
                let i = pdfedit::security::inspect(&bytes, password.as_deref());
                Response::Security(protocol::SecurityInfo { encrypted: i.encrypted, needs_password: i.needs_password, restrictions: i.restrictions, method: i.method })
            }
            Request::Unlock { bytes, password } => match pdfedit::security::unlock(&bytes, password.as_deref()) {
                Ok(out) => {
                    if check::verify_same_document(&bytes, password.as_deref(), &out, None).ok() {
                        Response::Bytes(out)
                    } else {
                        Response::Error("The unlocked copy didn't come out identical, so it isn't offered.".into())
                    }
                }
                Err(e) => Response::Error(e),
            },
            Request::Protect { bytes, current, new_password, allow_print, allow_copy, allow_edit } => {
                match pdfedit::security::protect(&bytes, current.as_deref(), &new_password, allow_print, allow_copy, allow_edit) {
                    Ok(out) => {
                        if check::verify_same_document(&bytes, current.as_deref(), &out, Some(&new_password)).ok() {
                            Response::Bytes(out)
                        } else {
                            Response::Error("The protected copy didn't come out identical, so it isn't offered.".into())
                        }
                    }
                    Err(e) => Response::Error(e),
                }
            }
            Request::Images { doc, page } => {
                let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
                match pdfedit::pdf::open(&d.bytes, d.password.as_deref()).map_err(|e| e.to_string()).and_then(|p| pdfedit::graphics::page_images(&p, page as usize)) {
                    Ok(v) => Response::Images(v.into_iter().map(|i| protocol::ImageInfo { id: i.id, rect: i.rect, draws: i.draws as u32, note: i.note }).collect()),
                    Err(e) => Response::Error(e),
                }
            }
        }
    }

    fn pages(&mut self, doc: u32, plan: Vec<protocol::PlanEntry>, sources: Vec<(String, u32)>) -> Response {
        let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
        let mut report = protocol::SaveReport { ok: false, warnings: vec![], out: None, pages: vec![], errors: vec![], checks: vec![], missing_fonts: vec![], stale: false };
        let main = match pdfedit::pdf::open(&d.bytes, d.password.as_deref()) {
            Ok(p) => p,
            Err(e) => return Response::Error(e.to_string()),
        };
        let mut others = std::collections::HashMap::new();
        let mut src_bytes: std::collections::HashMap<String, (Vec<u8>, Option<String>)> = std::collections::HashMap::new();
        src_bytes.insert("doc".into(), (d.bytes.clone(), d.password.clone()));
        for (key, id) in &sources {
            let Some(o) = self.docs.get(id) else { return Response::Error("An added PDF isn't open any more.".into()) };
            match pdfedit::pdf::open(&o.bytes, o.password.as_deref()) {
                Ok(p) => {
                    others.insert(key.clone(), p);
                    src_bytes.insert(key.clone(), (o.bytes.clone(), o.password.clone()));
                }
                Err(_) => return Response::Error("An added PDF needs a password: unlock it first under Passwords.".into()),
            }
        }
        let entries: Vec<pdfedit::pages::Entry> = plan
            .iter()
            .map(|e| match e {
                protocol::PlanEntry::Page { src, page, rotate } => pdfedit::pages::Entry::Page { src: src.clone(), page: *page as usize, rotate: *rotate },
                protocol::PlanEntry::Blank { width, height } => pdfedit::pages::Entry::Blank { width: *width, height: *height },
            })
            .collect();
        let password = d.password.clone();
        let out = match pdfedit::pages::build(main, others, &entries) {
            Ok(b) => b,
            Err(e) => {
                report.errors.push(e);
                return Response::Saved(Box::new(report));
            }
        };
        let want: Vec<check::Planned> = plan
            .iter()
            .map(|e| match e {
                protocol::PlanEntry::Blank { .. } => check::Planned::Blank,
                protocol::PlanEntry::Page { src, page, rotate } => {
                    let (b, p) = &src_bytes[src];
                    check::Planned::Page { bytes: b, password: p.as_deref(), page: *page as usize, rotate: *rotate }
                }
            })
            .collect();
        let v = check::verify_pages(&out, password.as_deref(), &want);
        report.checks = v.checks.iter().map(|c| CheckInfo { name: c.name.clone(), ok: c.ok, details: c.details.clone() }).collect();
        if !v.ok() {
            return Response::Saved(Box::new(report));
        }
        match Document::open(out.clone(), password.as_deref()) {
            Ok(view) => {
                report.pages = pages(&view);
                report.out = Some(self.add(out, password, view));
                report.ok = true;
            }
            Err(_) => report.errors.push("the new version could not be read back".into()),
        }
        Response::Saved(Box::new(report))
    }

    fn save_paragraph(&mut self, doc: u32, para_id: String, old: String, new: String) -> Response {
        let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
        let (bytes, password) = (d.bytes.clone(), d.password.clone());
        let mut report = protocol::SaveReport { ok: false, warnings: vec![], out: None, pages: vec![], errors: vec![], checks: vec![], missing_fonts: vec![], stale: false };
        let mut pdf = match pdfedit::pdf::open(&bytes, password.as_deref()) {
            Ok(p) => p,
            Err(e) => return Response::Error(e.to_string()),
        };
        let page: usize = para_id.split('|').nth(1).and_then(|p| p.parse().ok()).unwrap_or(0);
        let Some(para) = pdfedit::paragraphs::paragraphs(&pdf, page).ok().and_then(|v| v.into_iter().find(|p| p.id == para_id)) else {
            report.stale = true;
            report.errors.push(pdfedit::paragraphs::STALE.into());
            return Response::Saved(Box::new(report));
        };
        let r = match pdfedit::paragraphs::rewrap(&mut pdf, &para_id, &old, &new, &self.fonts) {
            Ok(r) => r,
            Err(e) => {
                report.stale = e == pdfedit::paragraphs::STALE;
                if let Some(name) = e.strip_prefix("needs the font ").and_then(|r| r.split(", which").next()) {
                    report.missing_fonts.push(name.into());
                }
                report.errors.push(e);
                return Response::Saved(Box::new(report));
            }
        };
        let out = match pdfedit::pdf::save(&mut pdf) {
            Ok(b) => b,
            Err(e) => {
                report.errors.push(e);
                return Response::Saved(Box::new(report));
            }
        };
        let exp: Vec<check::Expected> = r.old_lines.iter().map(|(p, rect, t)| check::Expected { page: *p, rect: *rect, old: t.clone(), new: String::new() }).collect();
        let add = vec![check::Added { page, rect: r.region, text: new.clone(), moved: false, old_rect: Some(para.rect) }];
        let v = check::verify_edits(&bytes, &out, password.as_deref(), &exp, &add, &[], &Default::default());
        report.checks = v.checks.iter().map(|c| CheckInfo { name: c.name.clone(), ok: c.ok, details: c.details.clone() }).collect();
        if !v.ok() {
            return Response::Saved(Box::new(report));
        }
        match Document::open(out.clone(), password.as_deref()) {
            Ok(view) => {
                report.pages = pages(&view);
                report.out = Some(self.add(out, password, view));
                report.ok = true;
            }
            Err(_) => report.errors.push("the new version could not be read back".into()),
        }
        Response::Saved(Box::new(report))
    }

    fn save(
        &mut self,
        doc: u32,
        edits: Vec<protocol::LineEditSpec>,
        moves: Vec<protocol::MoveSpec>,
        added: Vec<protocol::NewTextSpec>,
        images: Vec<protocol::ImageOpSpec>,
        items: Vec<protocol::ItemSpec>,
    ) -> Response {
        let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
        let (bytes, password) = (d.bytes.clone(), d.password.clone());
        let mut report = protocol::SaveReport { ok: false, warnings: vec![], out: None, pages: vec![], errors: vec![], checks: vec![], missing_fonts: vec![], stale: false };
        let mut pdf = match pdfedit::pdf::open(&bytes, password.as_deref()) {
            Ok(p) => p,
            Err(e) => return Response::Error(e.to_string()),
        };
        let edits: Vec<pdfedit::replace::LineEdit> =
            edits.into_iter().map(|e| pdfedit::replace::LineEdit { line_id: e.line_id, old: e.old, new: e.new }).collect();
        let moves: Vec<pdfedit::relocate::Move> = moves
            .into_iter()
            .map(|m| pdfedit::relocate::Move { line_id: m.line_id, old: m.old, page: m.page as usize, x: m.x, y: m.y, size: m.size, color: m.color })
            .collect();
        // your fonts, for a PDF without a usable font of its own: embedded first
        let mut added_specs = added;
        if added_specs.iter().any(|a| a.font_key.starts_with("lib:")) {
            if pdfedit::addtext::document_fonts(&pdf).iter().any(|f| f.usable) {
                report.errors.push("This PDF has fonts of its own: new text has to use one of them.".into());
                return Response::Saved(Box::new(report));
            }
            let mut embedded: std::collections::HashMap<(String, u32), String> = std::collections::HashMap::new();
            for a in added_specs.iter_mut().filter(|a| a.font_key.starts_with("lib:")) {
                let name = a.font_key.trim_start_matches("lib:").to_string();
                let k = (name.clone(), a.page);
                if !embedded.contains_key(&k) {
                    let Some(data) = pdfedit::replace::FontSource::find(&self.fonts, &name) else {
                        report.errors.push(format!("the font {name} isn't on this device any more"));
                        return Response::Saved(Box::new(report));
                    };
                    match pdfedit::addtext::embed_font(&mut pdf, a.page as usize, &data) {
                        Ok(key) => {
                            embedded.insert(k.clone(), key);
                        }
                        Err(e) => {
                            report.errors.push(e);
                            return Response::Saved(Box::new(report));
                        }
                    }
                }
                a.font_key = embedded[&k].clone();
            }
        }
        let added: Vec<pdfedit::addtext::NewText> = added_specs
            .into_iter()
            .map(|a| pdfedit::addtext::NewText::plain(a.page as usize, &a.font_key, a.size, a.color, a.x, a.y, &a.text))
            .collect();
        use pdfedit::graphics as g;
        let image_ops: Vec<g::ImageOp> = images
            .into_iter()
            .map(|i| g::ImageOp { id: i.id, action: match i.to { Some(r) => g::ImageAction::Move(r), None => g::ImageAction::Delete } })
            .collect();
        let items: Vec<g::Item> = items
            .into_iter()
            .map(|i| g::Item {
                kind: match i.kind {
                    protocol::ItemKind::Image { width, height, rgba, jpeg } => g::Kind::Image(g::Picture { width, height, rgba, jpeg }),
                    protocol::ItemKind::Ink => g::Kind::Ink,
                    protocol::ItemKind::Line => g::Kind::Line,
                    protocol::ItemKind::Rect => g::Kind::Rect,
                    protocol::ItemKind::Ellipse => g::Kind::Ellipse,
                    protocol::ItemKind::Highlight => g::Kind::Highlight,
                    protocol::ItemKind::Whiteout => g::Kind::Whiteout,
                },
                page: i.page as usize,
                rect: i.rect,
                points: i.points,
                color: i.color,
                width: i.width,
                fill: i.fill,
                opacity: i.opacity,
            })
            .collect();
        let o = match pdfedit::edit::run_all(&mut pdf, &edits, &moves, &added, &image_ops, &items, &Options::default(), &self.fonts) {
            Ok(o) => o,
            Err(e) => {
                report.stale = matches!(e, pdfedit::replace::EditError::Stale(_));
                report.errors.push(e.to_string());
                return Response::Saved(Box::new(report));
            }
        };
        report.errors = o.errors.clone();
        for w in o.edits.iter().flat_map(|e| e.warnings.iter()).chain(o.added.iter().filter_map(|a| a.error.as_ref())) {
            if let Some(name) = w.strip_prefix("needs the font ").and_then(|r| r.split(", which").next()) {
                if !report.missing_fonts.iter().any(|m| m == name) {
                    report.missing_fonts.push(name.to_string());
                }
            }
        }
        if !report.errors.is_empty() {
            return Response::Saved(Box::new(report));
        }
        let out = match pdfedit::pdf::save(&mut pdf) {
            Ok(b) => b,
            Err(e) => {
                report.errors.push(e);
                return Response::Saved(Box::new(report));
            }
        };
        let exp: Vec<check::Expected> = o.expected.iter().map(|e| check::Expected { page: e.page, rect: e.rect, old: e.old.clone(), new: e.new.clone() }).collect();
        let add: Vec<check::Added> = o.expect_added.iter().map(|e| check::Added { page: e.page, rect: e.rect, text: e.text.clone(), moved: e.moved, old_rect: None }).collect();
        for w in o.graphics.iter().chain(o.images.iter()).flat_map(|r| r.warnings.iter()) {
            if !report.warnings.contains(w) {
                report.warnings.push(w.clone());
            }
        }
        let v = check::verify_edits(&bytes, &out, password.as_deref(), &exp, &add, &o.regions, &o.image_delta);
        report.checks = v.checks.iter().map(|c| CheckInfo { name: c.name.clone(), ok: c.ok, details: c.details.clone() }).collect();
        if !v.ok() {
            return Response::Saved(Box::new(report));
        }
        match Document::open(out.clone(), password.as_deref()) {
            Ok(view) => {
                report.pages = pages(&view);
                report.out = Some(self.add(out, password, view));
                report.ok = true;
            }
            Err(_) => report.errors.push("the new version could not be read back".into()),
        }
        Response::Saved(Box::new(report))
    }

    fn font_list(&self) -> Vec<protocol::FontInfo> {
        self.fonts.fonts.iter().map(|(names, _)| protocol::FontInfo { names: names.clone() }).collect()
    }

    fn add(&mut self, bytes: Vec<u8>, password: Option<String>, view: Document) -> u32 {
        self.next += 1;
        self.docs.insert(self.next, Doc { bytes, password, view });
        self.next
    }

    fn replace(&mut self, doc: u32, specs: Vec<protocol::RuleSpec>, fit: protocol::Fit, align: protocol::Align, metadata: bool, strict: bool) -> Response {
        let Some(d) = self.docs.get(&doc) else { return Response::Error("That file isn't open any more.".into()) };
        let mut rules = Vec::new();
        for r in &specs {
            match pdfedit::rules::Rule::new(&r.find, &r.replace, r.regex, r.whole_word, r.ignore_case) {
                Ok(r) => rules.push(r),
                Err(e) => return Response::Error(e),
            }
        }
        let (bytes, password) = (d.bytes.clone(), d.password.clone());
        let mut pdf = match pdfedit::pdf::open(&bytes, password.as_deref()) {
            Ok(p) => p,
            Err(e) => return Response::Error(e.to_string()),
        };
        let opts = Options {
            fit: match fit {
                protocol::Fit::Flow => Fit::Flow,
                protocol::Fit::Keep => Fit::Keep,
                protocol::Fit::Squeeze => Fit::Squeeze,
            },
            align: match align {
                protocol::Align::Left => 0.0,
                protocol::Align::Center => 0.5,
                protocol::Align::Right => 1.0,
            },
            metadata,
        };
        let outcome = pdfedit::replace::replace_all(&mut pdf, &rules, &opts, &self.fonts);
        let edits: Vec<EditInfo> = outcome
            .edits
            .iter()
            .map(|e| EditInfo {
                where_: e.target.clone(),
                page: e.page as u32,
                old: e.old.clone(),
                new: e.new.clone(),
                ok: e.success,
                font_action: e.font_action.clone(),
                warnings: e.warnings.clone(),
            })
            .collect();
        let mut report = ReplaceReport {
            status: Status::Ok,
            out: None,
            unverified: None,
            pages: Vec::new(),
            edits,
            metadata: outcome.metadata.clone(),
            checks: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            missing_fonts: Vec::new(),
        };
        if !outcome.errors.is_empty() {
            // the search itself gave up: whatever it found so far is not the whole answer
            report.status = Status::Failed;
            report.errors = outcome.errors.clone();
            return Response::Replaced(Box::new(report));
        }
        if outcome.edits.is_empty() && outcome.metadata.is_empty() {
            report.status = Status::NoMatch;
            return Response::Replaced(Box::new(report));
        }
        for e in outcome.edits.iter().filter(|e| !e.success) {
            for w in &e.warnings {
                if let Some(name) = w.strip_prefix("needs the font ").and_then(|r| r.split(", which").next()) {
                    if !report.missing_fonts.iter().any(|m| m == name) {
                        report.missing_fonts.push(name.to_string());
                    }
                }
            }
            report.errors.push(format!("{}: {:?} → {:?} could not be changed ({})", e.target, e.old, e.new, e.warnings.join("; ")));
        }
        if strict && opts.fit == Fit::Squeeze && outcome.edits.iter().any(|e| e.width_change.abs() > 0.01) {
            report.errors.push("text had to be squeezed to fit, and only perfect results were asked for".into());
        }
        let out = match pdfedit::pdf::save(&mut pdf) {
            Ok(b) => b,
            Err(e) => {
                report.status = Status::Failed;
                report.errors.push(format!("the new file could not be written ({e})"));
                return Response::Replaced(Box::new(report));
            }
        };
        let new_strings: Vec<String> = outcome.edits.iter().filter(|e| e.success).map(|e| e.new.clone()).collect();
        let v = check::verify_replace(&bytes, &out, password.as_deref(), &rules, &new_strings);
        report.checks = v.checks.iter().map(|c| CheckInfo { name: c.name.clone(), ok: c.ok, details: c.details.clone() }).collect();
        if !report.errors.is_empty() || !v.ok() {
            report.status = Status::Failed;
            if report.errors.is_empty() {
                // only a check failed: keep it to be looked at, never offered as the result
                if let Ok(view) = Document::open(out.clone(), password.as_deref()) {
                    report.unverified = Some(self.add(out, password, view));
                }
            }
            return Response::Replaced(Box::new(report));
        }
        match Document::open(out.clone(), password.as_deref()) {
            Ok(view) => {
                report.pages = pages(&view);
                report.out = Some(self.add(out, password, view));
            }
            Err(_) => {
                report.status = Status::Failed;
                report.errors.push("the new file could not be read back".into());
            }
        }
        Response::Replaced(Box::new(report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_render_close() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/report.pdf")).unwrap();
        let mut e = Engine::default();
        let Response::Opened { doc, pages, .. } = e.handle(Request::Open { name: "r.pdf".into(), bytes, password: None }) else {
            panic!("not opened")
        };
        assert!(!pages.is_empty());
        assert!(matches!(e.handle(Request::Render { doc, page: 0, scale: 0.5 }), Response::Rendered { .. }));
        assert!(matches!(e.handle(Request::Render { doc, page: 999, scale: 0.5 }), Response::Error(_)));
        e.handle(Request::Close { doc });
        assert!(matches!(e.handle(Request::Render { doc, page: 0, scale: 0.5 }), Response::Error(_)));
    }

    #[test]
    fn replace_verify_and_compare() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/report.pdf")).unwrap();
        let mut e = Engine::default();
        let Response::Opened { doc, .. } = e.handle(Request::Open { name: "r.pdf".into(), bytes, password: None }) else { panic!() };
        let rule = |f: &str, r: &str| protocol::RuleSpec { find: f.into(), replace: r.into(), regex: false, whole_word: false, ignore_case: false };
        let Response::Replaced(rep) = e.handle(Request::Replace {
            doc,
            rules: vec![rule("2024", "2042")],
            fit: protocol::Fit::Flow,
            align: protocol::Align::Left,
            metadata: true,
            strict: false,
        }) else {
            panic!()
        };
        assert_eq!(rep.status, Status::Ok, "{rep:#?}");
        let out = rep.out.unwrap();
        let Response::Changes(c) = e.handle(Request::Changes { before: doc, after: out, page: 0 }) else { panic!() };
        assert!(!c.added.is_empty() && c.other.is_empty());
        assert!(matches!(e.handle(Request::Bytes { doc: out }), Response::Bytes(b) if b.starts_with(b"%PDF")));
        // a letter no font on this device has: refused, with the font named
        let Response::Replaced(rep) = e.handle(Request::Replace {
            doc,
            rules: vec![rule("2024", "2026")],
            fit: protocol::Fit::Flow,
            align: protocol::Align::Left,
            metadata: true,
            strict: false,
        }) else {
            panic!()
        };
        assert_eq!(rep.status, Status::Failed);
        assert!(rep.out.is_none() && !rep.missing_fonts.is_empty(), "{rep:#?}");
        let Response::Replaced(rep) = e.handle(Request::Replace {
            doc,
            rules: vec![rule("no such text", "x")],
            fit: protocol::Fit::Flow,
            align: protocol::Align::Left,
            metadata: true,
            strict: false,
        }) else {
            panic!()
        };
        assert_eq!(rep.status, Status::NoMatch);
    }

    #[test]
    fn garbage_is_refused_in_plain_words() {
        let mut e = Engine::default();
        let Response::Error(msg) = e.handle(Request::Open { name: "x".into(), bytes: b"nope".to_vec(), password: None }) else {
            panic!()
        };
        assert!(msg.contains("isn't a PDF"));
    }
}
