//! Page tools: reorder, turn, delete, insert blank pages, merge pages from
//! other PDFs, extract a selection. A plan lists the output's pages in order.
//! Pages are copied whole (content, annotations, links); the document itself
//! (metadata, outlines, encryption) is the main source's.
use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::pdf;

pub const MAX_PLAN: usize = 2000;

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// page `page` (0-based) of source `src` ("doc" is the main document), turned by `rotate`
    Page { src: String, page: usize, rotate: i64 },
    Blank { width: f64, height: f64 },
}

pub fn check_plan(plan: &[Entry], counts: &HashMap<String, usize>) -> Result<(), String> {
    if plan.is_empty() || plan.len() > MAX_PLAN {
        return Err(format!("A document needs 1 to {MAX_PLAN} pages."));
    }
    let mut seen = HashSet::new();
    for e in plan {
        match e {
            Entry::Blank { width, height } => {
                if ![width, height].iter().all(|v| v.is_finite() && (36.0..=14400.0).contains(*v)) {
                    return Err("A blank page must be from 36 to 14400 points wide and high.".into());
                }
            }
            Entry::Page { src, page, rotate } => {
                let Some(n) = counts.get(src) else { return Err("A page comes from a file that isn't there any more.".into()) };
                if page >= n {
                    return Err("A page in the list doesn't exist.".into());
                }
                if ![0, 90, 180, 270].contains(rotate) {
                    return Err("Pages can only be turned by quarter turns.".into());
                }
                if !seen.insert((src.clone(), *page)) {
                    return Err("A page can appear only once.".into());
                }
            }
        }
    }
    Ok(())
}

/// The page dictionary with every inherited attribute written into it.
fn standalone(doc: &Document, page: ObjectId) -> Dictionary {
    let mut d = doc.get_dictionary(page).cloned().unwrap_or_default();
    for key in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate"] {
        if d.has(key) {
            continue;
        }
        let mut id = d.get(b"Parent").ok().and_then(pdf::ref_id);
        let mut hops = 0;
        while let Some(cur) = id {
            let Ok(pd) = doc.get_dictionary(cur) else { break };
            if let Ok(v) = pd.get(key) {
                d.set(key, v.clone());
                break;
            }
            id = pd.get(b"Parent").ok().and_then(pdf::ref_id);
            hops += 1;
            if hops > 64 {
                break;
            }
        }
    }
    d
}

/// The page a destination leads to: `[page /Fit …]`, or a name looked up in `named`.
fn dest_page(doc: &Document, dest: &Object, named: &HashMap<Vec<u8>, ObjectId>) -> Option<ObjectId> {
    dest_page_at(doc, dest, named, 0)
}

fn dest_page_at(doc: &Document, dest: &Object, named: &HashMap<Vec<u8>, ObjectId>, depth: usize) -> Option<ObjectId> {
    // a damaged destination can refer to itself
    if depth > 8 {
        return None;
    }
    match pdf::resolve(doc, dest) {
        Object::Array(a) => a.first().and_then(pdf::ref_id),
        Object::Name(n) => named.get(n).copied(),
        Object::String(s, _) => named.get(s).copied(),
        Object::Dictionary(d) => d.get(b"D").ok().and_then(|o| dest_page_at(doc, o, named, depth + 1)),
        _ => None,
    }
}

/// The page a bookmark, link or opening action goes to (its /Dest, or a GoTo /A).
fn target_page(doc: &Document, d: &Dictionary, named: &HashMap<Vec<u8>, ObjectId>) -> Option<ObjectId> {
    if let Ok(dest) = d.get(b"Dest") {
        return dest_page(doc, dest, named);
    }
    let a = pdf::get_dict(doc, d, b"A")?;
    if pdf::get_name(doc, a, b"S") != Some(b"GoTo") {
        return None;
    }
    dest_page(doc, a.get(b"D").ok()?, named)
}

/// Every named destination: the catalog's /Dests and the /Names /Dests tree.
fn named_dests(doc: &Document) -> HashMap<Vec<u8>, ObjectId> {
    let mut out = HashMap::new();
    let none = HashMap::new();
    let Ok(cat) = doc.catalog() else { return out };
    if let Some(d) = pdf::get_dict(doc, cat, b"Dests") {
        for (k, v) in d.iter() {
            if let Some(p) = dest_page(doc, v, &none) {
                out.insert(k.clone(), p);
            }
        }
    }
    let mut stack: Vec<(&Dictionary, usize)> = pdf::get_dict(doc, cat, b"Names").and_then(|n| pdf::get_dict(doc, n, b"Dests")).map(|d| (d, 0)).into_iter().collect();
    let mut budget = 100_000;
    while let Some((node, depth)) = stack.pop() {
        if let Some(names) = pdf::get_array(doc, node, b"Names") {
            for pair in names.chunks(2) {
                if let [Object::String(k, _), v] = pair {
                    if let Some(p) = dest_page(doc, v, &none) {
                        out.insert(k.clone(), p);
                    }
                }
            }
        }
        if depth < 32 {
            for kid in pdf::get_array(doc, node, b"Kids").into_iter().flatten() {
                budget -= 1;
                if budget == 0 {
                    return out;
                }
                if let Some(k) = pdf::dict(doc, kid) {
                    stack.push((k, depth + 1));
                }
            }
        }
    }
    out
}

/// Rebuild one level of the bookmark tree without the bookmarks that led to a
/// removed page. A bookmark with surviving ones under it stays as a heading
/// that goes nowhere. Returns (first, last, visible count) of what is left.
fn prune_outline(doc: &mut Document, parent: ObjectId, removed: &HashSet<ObjectId>, named: &HashMap<Vec<u8>, ObjectId>, depth: usize, seen: &mut HashSet<ObjectId>) -> Option<(ObjectId, ObjectId, i64)> {
    let mut items = Vec::new();
    let mut cur = doc.get_dictionary(parent).ok().and_then(|d| d.get(b"First").ok()).and_then(pdf::ref_id);
    while let Some(id) = cur {
        if !seen.insert(id) || items.len() > 100_000 {
            break;
        }
        let Ok(d) = doc.get_dictionary(id) else { break };
        cur = d.get(b"Next").ok().and_then(pdf::ref_id);
        items.push(id);
    }
    let mut left: Vec<(ObjectId, i64)> = Vec::new();
    for id in items {
        let dead = doc.get_dictionary(id).ok().and_then(|d| target_page(doc, d, named)).is_some_and(|p| removed.contains(&p));
        let kids = if depth < 64 { prune_outline(doc, id, removed, named, depth + 1, seen) } else { None };
        let Ok(d) = doc.get_dictionary_mut(id) else { continue };
        let open = d.get(b"Count").ok().and_then(pdf::num).is_none_or(|c| c > 0.0);
        for k in [&b"First"[..], b"Last", b"Count"] {
            d.remove(k);
        }
        let mut shown = 0;
        match kids {
            Some((first, last, n)) => {
                d.set("First", Object::Reference(first));
                d.set("Last", Object::Reference(last));
                d.set("Count", Object::Integer(if open { n } else { -n }));
                shown = if open { n } else { 0 };
                if dead {
                    d.remove(b"Dest");
                    d.remove(b"A");
                }
            }
            None if dead => continue,
            None => {}
        }
        left.push((id, 1 + shown));
    }
    for (i, (id, _)) in left.iter().enumerate() {
        let Ok(d) = doc.get_dictionary_mut(*id) else { continue };
        d.set("Parent", Object::Reference(parent));
        d.remove(b"Prev");
        d.remove(b"Next");
        if i > 0 {
            d.set("Prev", Object::Reference(left[i - 1].0));
        }
        if let Some((next, _)) = left.get(i + 1) {
            d.set("Next", Object::Reference(*next));
        }
    }
    Some((left.first()?.0, left.last()?.0, left.iter().map(|l| l.1).sum()))
}

/// Entries of the tag tree whose whole content was on removed pages. An entry
/// often doesn't name its page itself: the page comes from the entry above it,
/// or from each piece of content it points at. Such an entry can repeat the
/// page's text (alternative or actual text), so it must go with the page.
fn dead_tags(doc: &Document, removed: &HashSet<ObjectId>, gone: &HashSet<ObjectId>) -> HashSet<ObjectId> {
    /// Some(dead?) for an entry; None for one being worked out further up (a
    /// loop in a damaged tree), which then counts for nothing either way.
    #[allow(clippy::too_many_arguments)]
    fn visit(doc: &Document, id: ObjectId, page: Option<ObjectId>, removed: &HashSet<ObjectId>, gone: &HashSet<ObjectId>, memo: &mut HashMap<ObjectId, Option<bool>>, depth: usize) -> Option<bool> {
        if let Some(known) = memo.get(&id) {
            return *known;
        }
        let Ok(d) = doc.get_dictionary(id) else { return Some(false) };
        let page = d.get(b"Pg").ok().and_then(pdf::ref_id).or(page);
        let on_removed = |p: Option<ObjectId>| p.is_some_and(|p| removed.contains(&p));
        // past the limits nothing more is looked at: an entry of a removed page goes
        if depth > 200 || memo.len() > 2_000_000 {
            return Some(on_removed(page));
        }
        memo.insert(id, None);
        let items: Vec<&Object> = match d.get(b"K") {
            Ok(Object::Array(a)) => a.iter().collect(),
            Ok(o) => vec![o],
            Err(_) => Vec::new(),
        };
        let (mut any, mut all) = (false, true);
        for item in items {
            // a piece of content, written here or as an object of its own
            let piece = match item {
                Object::Dictionary(m) => Some(m),
                Object::Reference(r) => match doc.objects.get(r) {
                    Some(Object::Dictionary(m)) if matches!(m.get(b"Type").ok().and_then(|t| t.as_name().ok()), Some(b"MCR") | Some(b"OBJR")) => Some(m),
                    _ => None,
                },
                _ => None,
            };
            let is_dead = match (item, piece) {
                (_, Some(m)) => {
                    let p = m.get(b"Pg").ok().and_then(pdf::ref_id).or(page);
                    Some(on_removed(p) || m.get(b"Obj").ok().and_then(pdf::ref_id).is_some_and(|o| gone.contains(&o)))
                }
                (Object::Integer(_), _) => Some(on_removed(page)),
                (Object::Reference(r), _) => visit(doc, *r, page, removed, gone, memo, depth + 1),
                _ => Some(false),
            };
            if let Some(dd) = is_dead {
                any = true;
                all &= dd;
            }
        }
        // an entry that names a removed page as its own goes whatever it holds
        let own = d.get(b"Pg").ok().and_then(pdf::ref_id).is_some_and(|p| removed.contains(&p));
        let is_dead = own || if any { all } else { on_removed(page) };
        memo.insert(id, Some(is_dead));
        Some(is_dead)
    }
    /// The page an entry takes from the entries above it.
    fn inherited(doc: &Document, id: ObjectId) -> Option<ObjectId> {
        let mut cur = doc.get_dictionary(id).ok()?.get(b"P").ok().and_then(pdf::ref_id);
        for _ in 0..200 {
            let d = doc.get_dictionary(cur?).ok()?;
            if let Some(p) = d.get(b"Pg").ok().and_then(pdf::ref_id) {
                return Some(p);
            }
            cur = d.get(b"P").ok().and_then(pdf::ref_id);
        }
        None
    }
    let mut memo: HashMap<ObjectId, Option<bool>> = HashMap::new();
    if let Some(root) = doc.catalog().ok().and_then(|c| c.get(b"StructTreeRoot").ok()).and_then(pdf::ref_id) {
        memo.insert(root, Some(false));
        let tops: Vec<ObjectId> = match doc.get_dictionary(root).ok().and_then(|rd| rd.get(b"K").ok()) {
            Some(Object::Array(a)) => a.iter().filter_map(pdf::ref_id).collect(),
            Some(o) => pdf::ref_id(o).into_iter().collect(),
            None => Vec::new(),
        };
        for t in tops {
            visit(doc, t, None, removed, gone, &mut memo, 0);
        }
    }
    // entries the tree doesn't lead to (only the per-page list of tags does), judged the same way
    let strays: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter(|(id, o)| {
            !memo.contains_key(id)
                && matches!(o, Object::Dictionary(d) if d.has(b"Pg")
                    || d.get(b"Type").ok().and_then(|t| t.as_name().ok()) == Some(b"StructElem")
                    || (d.has(b"S") && d.has(b"P") && d.has(b"K")))
        })
        .map(|(id, _)| *id)
        .collect();
    for id in strays {
        let page = inherited(doc, id);
        visit(doc, id, page, removed, gone, &mut memo, 0);
    }
    memo.into_iter().filter(|(_, v)| *v == Some(true)).map(|(id, _)| id).collect()
}

/// Take the `removed` pages out of the document for good: bookmarks, links and
/// the opening action that led to them go (or stop leading anywhere), and the
/// page objects themselves become empty, so whatever else still mentions them
/// (named destinations, the tag tree, form fields) can't keep their content in
/// the file.
fn forget_pages(doc: &mut Document, removed: &HashSet<ObjectId>) {
    if removed.is_empty() {
        return;
    }
    let named = named_dests(doc);
    let cat_id = doc.trailer.get(b"Root").ok().and_then(pdf::ref_id);
    // bookmarks
    let outlines = doc.catalog().ok().and_then(|c| c.get(b"Outlines").ok()).and_then(pdf::ref_id);
    if let Some(root) = outlines {
        let left = prune_outline(doc, root, removed, &named, 0, &mut HashSet::new());
        match left {
            Some((first, last, n)) => {
                if let Ok(d) = doc.get_dictionary_mut(root) {
                    d.set("First", Object::Reference(first));
                    d.set("Last", Object::Reference(last));
                    d.set("Count", Object::Integer(n));
                }
            }
            None => {
                if let Some(Ok(c)) = cat_id.map(|id| doc.get_dictionary_mut(id)) {
                    c.remove(b"Outlines");
                }
            }
        }
    }
    // the action run on opening
    let opens_removed = doc.catalog().ok().and_then(|c| {
        let o = c.get(b"OpenAction").ok()?;
        match pdf::resolve(doc, o) {
            Object::Dictionary(a) if pdf::get_name(doc, a, b"S") == Some(b"GoTo") => dest_page(doc, a.get(b"D").ok()?, &named),
            Object::Dictionary(_) => None,
            _ => dest_page(doc, o, &named),
        }
    });
    if opens_removed.is_some_and(|p| removed.contains(&p)) {
        if let Some(Ok(c)) = cat_id.map(|id| doc.get_dictionary_mut(id)) {
            c.remove(b"OpenAction");
        }
    }
    // links on the pages that stay: the link stays, it just no longer goes anywhere
    let annots: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter(|(_, o)| matches!(o, Object::Dictionary(d) if d.get(b"Subtype").ok().and_then(|s| s.as_name().ok()) == Some(b"Link")))
        .filter(|(_, o)| matches!(o, Object::Dictionary(d) if target_page(doc, d, &named).is_some_and(|p| removed.contains(&p))))
        .map(|(id, _)| *id)
        .collect();
    for id in annots {
        if let Ok(d) = doc.get_dictionary_mut(id) {
            d.remove(b"Dest");
            d.remove(b"A");
        }
    }
    // what belonged to the removed pages alone goes with them: their form
    // fields and comments (with the text they show) and their entries in the
    // tag tree (which can carry the text again, as alternative text)
    let mut gone: HashSet<ObjectId> = removed.clone();
    for id in removed {
        let annots: Vec<ObjectId> = doc
            .get_dictionary(*id)
            .ok()
            .and_then(|d| pdf::get_array(doc, d, b"Annots"))
            .map(|a| a.iter().filter_map(pdf::ref_id).collect())
            .unwrap_or_default();
        gone.extend(annots);
    }
    // comments and fields that name a removed page as theirs
    let page_of = |d: &Dictionary, key: &[u8]| d.get(key).ok().and_then(pdf::ref_id).is_some_and(|p| removed.contains(&p));
    let tied: Vec<ObjectId> =
        doc.objects.iter().filter(|(_, o)| matches!(o, Object::Dictionary(d) if d.has(b"Subtype") && page_of(d, b"P"))).map(|(id, _)| *id).collect();
    gone.extend(tied);
    // a field shown only on removed pages goes too: from each piece that went,
    // up through the fields it belongs to, while all of a field's pieces are gone
    let mut work: Vec<ObjectId> = gone.iter().copied().collect();
    let mut steps = 0usize;
    while let Some(id) = work.pop() {
        steps += 1;
        if steps > 1_000_000 {
            break;
        }
        let Some(parent) = doc.get_dictionary(id).ok().and_then(|d| d.get(b"Parent").ok()).and_then(pdf::ref_id) else { continue };
        if gone.contains(&parent) {
            continue;
        }
        let emptied = matches!(doc.objects.get(&parent), Some(Object::Dictionary(d)) if (d.has(b"T") || d.has(b"FT"))
            && matches!(d.get(b"Kids"), Ok(Object::Array(k)) if !k.is_empty() && k.iter().all(|r| pdf::ref_id(r).is_some_and(|r| gone.contains(&r)))));
        if emptied {
            gone.insert(parent);
            work.push(parent);
        }
    }
    // tags whose whole content was on removed pages
    let tags = dead_tags(doc, removed, &gone);
    gone.extend(tags);
    // lists that named them (a form's fields, a field's pieces, a tag's children) no longer do
    let drop_refs = |o: &mut Object| {
        if let Object::Array(a) = o {
            a.retain(|r| !pdf::ref_id(r).is_some_and(|id| gone.contains(&id)));
        }
    };
    for o in doc.objects.values_mut() {
        let d = match o {
            Object::Dictionary(d) => d,
            Object::Stream(s) => &mut s.dict,
            _ => continue,
        };
        for key in [&b"Fields"[..], b"Kids", b"K", b"CO"] {
            if let Ok(v) = d.get_mut(key) {
                drop_refs(v);
            }
        }
        if d.get(b"K").ok().and_then(pdf::ref_id).is_some_and(|k| gone.contains(&k)) {
            d.remove(b"K");
        }
        if let Ok(Object::Dictionary(form)) = d.get_mut(b"AcroForm") {
            for key in [&b"Fields"[..], b"CO"] {
                if let Ok(v) = form.get_mut(key) {
                    drop_refs(v);
                }
            }
        }
    }
    for id in gone {
        doc.objects.insert(id, Object::Null);
    }
}

/// The output of `plan`. `main` is the main document (opened, keeps its
/// encryption); `others` are added PDFs (opened without a password).
pub fn build(mut main: Document, mut others: HashMap<String, Document>, plan: &[Entry]) -> Result<Vec<u8>, String> {
    let mut counts: HashMap<String, usize> = HashMap::from([("doc".to_string(), main.get_pages().len())]);
    for (k, d) in &others {
        counts.insert(k.clone(), d.get_pages().len());
    }
    check_plan(plan, &counts)?;
    let main_pages: Vec<ObjectId> = main.get_pages().into_values().collect();
    // other documents' objects join the main one under new numbers
    let mut other_pages: HashMap<String, Vec<ObjectId>> = HashMap::new();
    let mut other_dicts: HashMap<(String, usize), Dictionary> = HashMap::new();
    for (k, d) in others.iter_mut() {
        d.renumber_objects_with(main.max_id + 1);
        let pages: Vec<ObjectId> = d.get_pages().into_values().collect();
        for (i, p) in pages.iter().enumerate() {
            other_dicts.insert((k.clone(), i), standalone(d, *p));
        }
        main.max_id = main.max_id.max(d.max_id);
        main.objects.extend(std::mem::take(&mut d.objects));
        other_pages.insert(k.clone(), pages);
    }
    let root_pages = main
        .catalog()
        .ok()
        .and_then(|c| c.get(b"Pages").ok())
        .and_then(pdf::ref_id)
        .ok_or("this PDF has no page list")?;
    let mut kids = Vec::new();
    for e in plan {
        let mut d = match e {
            Entry::Blank { width, height } => {
                let mut d = Dictionary::new();
                d.set("Type", Object::Name(b"Page".to_vec()));
                d.set("MediaBox", Object::Array(vec![0.into(), 0.into(), Object::Real(*width), Object::Real(*height)]));
                d.set("Resources", Object::Dictionary(Dictionary::new()));
                d
            }
            Entry::Page { src, page, rotate } => {
                let mut d = if src == "doc" { standalone(&main, main_pages[*page]) } else { other_dicts[&(src.clone(), *page)].clone() };
                let r = d.get(b"Rotate").ok().and_then(pdf::num).unwrap_or(0.0) as i64;
                let nr = (r + rotate).rem_euclid(360);
                if nr == 0 {
                    d.remove(b"Rotate");
                } else {
                    d.set("Rotate", Object::Integer(nr));
                }
                d
            }
        };
        d.set("Parent", Object::Reference(root_pages));
        let id = match e {
            Entry::Page { src, page, .. } if src == "doc" => {
                let id = main_pages[*page];
                main.objects.insert(id, Object::Dictionary(d));
                id
            }
            Entry::Page { src, page, .. } => {
                let id = other_pages[src][*page];
                main.objects.insert(id, Object::Dictionary(d));
                id
            }
            Entry::Blank { .. } => main.add_object(d),
        };
        kids.push(Object::Reference(id));
    }
    // pages that were left out: nothing may keep them (or what they show) in the file
    let kept: HashSet<ObjectId> = kids.iter().filter_map(pdf::ref_id).collect();
    let removed: HashSet<ObjectId> =
        main_pages.iter().chain(other_pages.values().flatten()).copied().filter(|id| !kept.contains(id)).collect();
    forget_pages(&mut main, &removed);
    let rp = main.get_dictionary_mut(root_pages).map_err(|e| e.to_string())?;
    rp.set("Count", Object::Integer(kids.len() as i64));
    rp.set("Kids", Object::Array(kids));
    for k in [&b"Resources"[..], b"MediaBox", b"CropBox", b"Rotate", b"Parent"] {
        rp.remove(k);
    }
    main.prune_objects();
    pdf::save(&mut main)
}
