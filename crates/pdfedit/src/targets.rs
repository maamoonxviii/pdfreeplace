//! Everything that draws text: pages, the Form XObjects they use (shared ones
//! once), and annotation appearances (form fields, comments, stamps).
use std::collections::HashSet;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::pdf;

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Page(ObjectId),
    Stream(ObjectId),
}

#[derive(Debug, Clone)]
pub struct Target {
    /// "page 3", "page 3 > XObject /Fm1", "page 1 > Widget annotation /N"
    pub label: String,
    /// 0-based page it belongs to
    pub page: usize,
    pub source: Source,
    pub resources: Option<Dictionary>,
}

/// The page's resources, inherited from its ancestors when it has none.
pub fn page_resources(doc: &Document, page: ObjectId) -> Option<Dictionary> {
    let mut id = Some(page);
    let mut guard = 0;
    while let Some(cur) = id {
        let d = doc.get_dictionary(cur).ok()?;
        if let Some(r) = pdf::get_dict(doc, d, b"Resources") {
            return Some(r.clone());
        }
        id = d.get(b"Parent").ok().and_then(pdf::ref_id);
        guard += 1;
        if guard > 64 {
            break;
        }
    }
    None
}

fn forms(doc: &Document, res: Option<&Dictionary>, page: usize, label: &str, seen: &mut HashSet<ObjectId>, out: &mut Vec<Target>, depth: usize) {
    if depth > 12 {
        return;
    }
    let Some(xobjs) = res.and_then(|r| pdf::get_dict(doc, r, b"XObject")) else { return };
    let mut names: Vec<_> = xobjs.iter().collect();
    names.sort_by(|a, b| a.0.cmp(b.0));
    for (name, obj) in names {
        let Some(id) = pdf::ref_id(obj) else { continue };
        let Ok(Object::Stream(s)) = doc.get_object(id) else { continue };
        if pdf::get_name(doc, &s.dict, b"Subtype") != Some(b"Form") || !seen.insert(id) {
            continue;
        }
        let own = pdf::get_dict(doc, &s.dict, b"Resources").cloned().or_else(|| res.cloned());
        let sub = format!("{label} > XObject /{}", String::from_utf8_lossy(name));
        out.push(Target { label: sub.clone(), page, source: Source::Stream(id), resources: own.clone() });
        forms(doc, own.as_ref(), page, &sub, seen, out, depth + 1);
    }
}

pub fn targets(doc: &Document) -> Vec<Target> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let acro_dr = doc
        .catalog()
        .ok()
        .and_then(|c| pdf::get_dict(doc, c, b"AcroForm"))
        .and_then(|a| pdf::get_dict(doc, a, b"DR"))
        .cloned();
    for (i, (_, page_id)) in doc.get_pages().into_iter().enumerate() {
        let res = page_resources(doc, page_id);
        let label = format!("page {}", i + 1);
        out.push(Target { label: label.clone(), page: i, source: Source::Page(page_id), resources: res.clone() });
        forms(doc, res.as_ref(), i, &label, &mut seen, &mut out, 0);
        let Ok(pd) = doc.get_dictionary(page_id) else { continue };
        let Some(annots) = pdf::get_array(doc, pd, b"Annots") else { continue };
        for a in annots {
            let Some(ad) = pdf::dict(doc, a) else { continue };
            let Some(ap) = pdf::get_dict(doc, ad, b"AP") else { continue };
            let kind = pdf::get_name(doc, ad, b"Subtype").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or("Annot".into());
            for key in [&b"N"[..], b"D", b"R"] {
                let Ok(entry) = ap.get(key) else { continue };
                let mut streams: Vec<(String, ObjectId)> = Vec::new();
                match (pdf::ref_id(entry), pdf::resolve(doc, entry)) {
                    (Some(id), Object::Stream(_)) => streams.push((String::from_utf8_lossy(key).into_owned(), id)),
                    (_, Object::Dictionary(states)) => {
                        for (state, st) in states.iter() {
                            if let (Some(id), Object::Stream(_)) = (pdf::ref_id(st), pdf::resolve(doc, st)) {
                                streams.push((format!("{}{}", String::from_utf8_lossy(key), String::from_utf8_lossy(state)), id));
                            }
                        }
                    }
                    _ => {}
                }
                for (k, id) in streams {
                    if !seen.insert(id) {
                        continue;
                    }
                    let Ok(Object::Stream(s)) = doc.get_object(id) else { continue };
                    let ares = pdf::get_dict(doc, &s.dict, b"Resources").cloned().or_else(|| acro_dr.clone());
                    let lab = format!("page {} > {} annotation /{}", i + 1, kind, k);
                    out.push(Target { label: lab.clone(), page: i, source: Source::Stream(id), resources: ares.clone() });
                    forms(doc, ares.as_ref(), i, &lab, &mut seen, &mut out, 0);
                }
            }
        }
    }
    out
}

impl Target {
    pub fn content(&self, doc: &Document) -> Vec<u8> {
        match self.source {
            Source::Page(id) => pdf::page_content(doc, id),
            Source::Stream(id) => match doc.get_object(id) {
                Ok(Object::Stream(s)) => crate::pdf::decoded(s),
                _ => Vec::new(),
            },
        }
    }

    pub fn operations(&self, doc: &Document) -> Result<Vec<Operation>, String> {
        Content::decode(&self.content(doc)).map(|c| c.operations).map_err(|e| e.to_string())
    }

    /// Replace the drawing of this target with `ops`.
    pub fn write(&self, doc: &mut Document, ops: Vec<Operation>) -> Result<(), String> {
        let data = Content { operations: ops }.encode().map_err(|e| e.to_string())?;
        match self.source {
            Source::Page(id) => {
                let mut s = Stream::new(Dictionary::new(), data);
                let _ = s.compress();
                let sid = doc.add_object(s);
                let page = doc.get_dictionary_mut(id).map_err(|e| e.to_string())?;
                page.set("Contents", Object::Reference(sid));
                Ok(())
            }
            Source::Stream(id) => match doc.get_object_mut(id) {
                Ok(Object::Stream(s)) => {
                    s.dict.remove(b"DecodeParms");
                    s.set_plain_content(data);
                    let _ = s.compress();
                    Ok(())
                }
                _ => Err("the element to edit is gone".into()),
            },
        }
    }

    /// Bounding box of a form/appearance (its own space), for pages the MediaBox.
    pub fn bbox(&self, doc: &Document) -> Option<[f64; 4]> {
        let d = match self.source {
            Source::Page(id) => doc.get_dictionary(id).ok()?,
            Source::Stream(id) => match doc.get_object(id).ok()? {
                Object::Stream(s) => &s.dict,
                _ => return None,
            },
        };
        let key: &[u8] = if matches!(self.source, Source::Page(_)) { b"MediaBox" } else { b"BBox" };
        let v = pdf::nums(doc, pdf::get_array(doc, d, key)?);
        (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
    }
}
