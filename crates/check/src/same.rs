//! Two questions answered from the files' objects rather than from drawing:
//! which pages are made of exactly the same objects in both files (they need
//! not be drawn and compared), and whether the result still carries objects
//! nothing uses (content that was replaced or removed must not stay behind).
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;

use lopdf::{Dictionary, Document, Object, ObjectId};

/// Feeds everything a page is made of into `h`, in a form that doesn't depend
/// on object numbers. Other pages are not followed (a link to page 5 doesn't
/// make page 5 part of this page).
struct Walk<'a> {
    doc: &'a Document,
    h: std::collections::hash_map::DefaultHasher,
    seen: HashMap<ObjectId, usize>,
    budget: usize,
}

impl Walk<'_> {
    fn is_page(&self, id: ObjectId) -> bool {
        matches!(self.doc.objects.get(&id), Some(Object::Dictionary(d))
            if matches!(d.get(b"Type").ok().and_then(|t| t.as_name().ok()), Some(b"Page") | Some(b"Pages")))
    }

    fn dict(&mut self, d: &Dictionary, skip_parent: bool, depth: usize) {
        self.h.write_u8(b'<');
        let mut keys: Vec<(&Vec<u8>, &Object)> = d.iter().collect();
        keys.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in keys {
            if skip_parent && k == b"Parent" {
                continue;
            }
            self.h.write(k);
            self.h.write_u8(0);
            self.object(v, depth + 1);
        }
        self.h.write_u8(b'>');
    }

    fn object(&mut self, o: &Object, depth: usize) {
        if self.budget == 0 || depth > 200 {
            // too deep or too large to be sure: never call such a page "the same"
            self.budget = 0;
            return;
        }
        self.budget -= 1;
        match o {
            Object::Null => self.h.write_u8(b'n'),
            Object::Boolean(b) => self.h.write(&[b'b', *b as u8]),
            Object::Integer(i) => {
                self.h.write_u8(b'i');
                self.h.write_i64(*i);
            }
            Object::Real(r) => {
                self.h.write_u8(b'r');
                self.h.write_u64((*r as f64).to_bits());
            }
            Object::Name(n) => {
                self.h.write_u8(b'/');
                self.h.write(n);
                self.h.write_u8(0);
            }
            Object::String(s, _) => {
                self.h.write_u8(b'(');
                self.h.write_usize(s.len());
                self.h.write(s);
            }
            Object::Array(a) => {
                self.h.write_u8(b'[');
                self.h.write_usize(a.len());
                for x in a {
                    self.object(x, depth + 1);
                }
            }
            Object::Dictionary(d) => self.dict(d, false, depth),
            Object::Stream(s) => {
                self.h.write_u8(b's');
                self.dict(&s.dict, false, depth);
                self.h.write_usize(s.content.len());
                self.h.write(&s.content);
            }
            Object::Reference(id) => {
                if let Some(n) = self.seen.get(id) {
                    self.h.write_u8(b'R');
                    self.h.write_usize(*n);
                } else if self.is_page(*id) {
                    self.h.write_u8(b'P');
                } else {
                    let n = self.seen.len();
                    self.seen.insert(*id, n);
                    self.h.write_u8(b'O');
                    match self.doc.objects.get(id) {
                        Some(t) => self.object(t, depth + 1),
                        None => self.h.write_u8(b'n'),
                    }
                }
            }
        }
    }
}

/// What a page inherits from the nodes above it.
fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut id = Some(page);
    for _ in 0..64 {
        let d = doc.get_dictionary(id?).ok()?;
        if let Ok(v) = d.get(key) {
            return Some(v);
        }
        id = d.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

fn page_print(doc: &Document, page: ObjectId) -> Option<u64> {
    let mut w = Walk { doc, h: Default::default(), seen: HashMap::from([(page, 0)]), budget: 2_000_000 };
    w.dict(doc.get_dictionary(page).ok()?, true, 0);
    for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
        w.h.write(key);
        match inherited(doc, page, key) {
            Some(v) => w.object(v, 1),
            None => w.h.write_u8(b'-'),
        }
    }
    // what the whole document says about drawing: layers and form defaults
    if let Ok(cat) = doc.catalog() {
        for key in [&b"OCProperties"[..], b"AcroForm"] {
            w.h.write(key);
            match cat.get(key) {
                Ok(v) => w.object(v, 1),
                Err(_) => w.h.write_u8(b'-'),
            }
        }
    }
    (w.budget > 0).then(|| w.h.finish())
}

/// For each page: is it made of exactly the same objects in `org` and `out`?
/// All false when that can't be told (unreadable, different page counts).
pub fn pages(org: &[u8], out: &[u8], password: Option<&str>) -> Vec<bool> {
    let (Ok(a), Ok(b)) = (pdfedit::pdf::open(org, password), pdfedit::pdf::open(out, password)) else { return Vec::new() };
    let (pa, pb): (Vec<ObjectId>, Vec<ObjectId>) = (a.get_pages().into_values().collect(), b.get_pages().into_values().collect());
    if pa.len() != pb.len() {
        return Vec::new();
    }
    pa.iter().zip(&pb).map(|(x, y)| matches!((page_print(&a, *x), page_print(&b, *y)), (Some(p), Some(q)) if p == q)).collect()
}

/// Objects in `out` that nothing refers to, and pages outside its page list:
/// content that was replaced or removed and could still be dug out of the file.
pub fn leftovers(out: &[u8], password: Option<&str>) -> Vec<String> {
    let Ok(mut doc) = pdfedit::pdf::open(out, password) else { return Vec::new() };
    let mut d = Vec::new();
    let listed: HashSet<ObjectId> = doc.get_pages().into_values().collect();
    let stray = doc
        .objects
        .iter()
        .filter(|(id, o)| matches!(o, Object::Dictionary(p) if p.get(b"Type").ok().and_then(|t| t.as_name().ok()) == Some(b"Page")) && !listed.contains(id))
        .count();
    if stray > 0 {
        d.push(format!("the result still holds {stray} page(s) that aren't in its page list (removed pages could be recovered)"));
    }
    // with drawing data: an unused stream is where removed text or pictures would hide
    // (the file's own index of objects is an object too, and isn't content)
    let index: HashSet<ObjectId> = doc
        .objects
        .iter()
        .filter(|(_, o)| matches!(o, Object::Stream(s) if matches!(s.dict.get(b"Type").ok().and_then(|t| t.as_name().ok()), Some(b"XRef") | Some(b"ObjStm"))))
        .map(|(id, _)| *id)
        .collect();
    let unused = doc.prune_objects();
    let n = unused.iter().filter(|id| !index.contains(id)).count();
    if n > 0 {
        d.push(format!("the result still holds {n} unused object(s) (replaced or removed content could be recovered)"));
    }
    d
}
