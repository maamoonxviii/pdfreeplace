//! One editor save: line edits, moves (resize, recolour) and new text, in the
//! order that keeps each valid, with what the checker must expect.
use std::collections::HashMap;

use lopdf::Document;

use crate::addtext::{AddResult, NewText, add_text};
use crate::lines::lines_by_id;
use crate::relocate::{self, Move};
use crate::replace::{Edit, EditError, FontSource, LineEdit, Options, edit_lines};

/// A line as it should read afterwards, on one page it is drawn on (view space).
#[derive(Debug, Clone)]
pub struct ExpectLine {
    pub page: usize,
    pub rect: [f64; 4],
    pub old: String,
    pub new: String,
}

/// Text that should appear (new, or a moved line in its new place).
#[derive(Debug, Clone)]
pub struct ExpectAdded {
    pub page: usize,
    pub rect: [f64; 4],
    pub text: String,
    pub moved: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub graphics: Vec<crate::graphics::GResult>,
    pub images: Vec<crate::graphics::GResult>,
    /// areas drawn items and image edits may change: (page, view rect)
    pub regions: Vec<(usize, [f64; 4])>,
    /// change in each page's number of drawn images
    pub image_delta: HashMap<usize, i64>,
    pub edits: Vec<Edit>,
    /// per move: Ok(places drawn) or why not
    pub moves: Vec<Result<usize, String>>,
    pub added: Vec<AddResult>,
    pub expected: Vec<ExpectLine>,
    pub expect_added: Vec<ExpectAdded>,
    pub errors: Vec<String>,
}

pub fn run(doc: &mut Document, edits: &[LineEdit], moves: &[Move], new_text: &[NewText], opts: &Options, source: &dyn FontSource) -> Result<Outcome, EditError> {
    run_all(doc, edits, moves, new_text, &[], &[], opts, source)
}

/// Everything one editor save can do. Order: moves planned, lines edited and
/// moved lines deleted, moves replayed, new text, image moves/deletes, drawn items.
#[allow(clippy::too_many_arguments)]
pub fn run_all(
    doc: &mut Document,
    edits: &[LineEdit],
    moves: &[Move],
    new_text: &[NewText],
    image_ops: &[crate::graphics::ImageOp],
    items: &[crate::graphics::Item],
    opts: &Options,
    source: &dyn FontSource,
) -> Result<Outcome, EditError> {
    let mut out = Outcome::default();
    for m in moves {
        if edits.iter().any(|e| e.line_id == m.line_id) {
            return Err(EditError::Twice(m.line_id.clone()));
        }
    }
    let ids: Vec<String> = edits.iter().map(|e| e.line_id.clone()).chain(moves.iter().map(|m| m.line_id.clone())).collect();
    let lines = lines_by_id(doc, &ids);
    for id in &ids {
        if !lines.contains_key(id) {
            return Err(EditError::Stale(id.clone()));
        }
    }
    // moves are worked out on the document as it is now
    let planned = relocate::plan(doc, moves, &lines)?;
    let mut all_edits: Vec<LineEdit> = edits.to_vec();
    let mut ok_moves = Vec::new();
    for (m, p) in moves.iter().zip(planned) {
        match p {
            Ok(p) => {
                all_edits.push(LineEdit { line_id: m.line_id.clone(), old: m.old.clone(), new: String::new() });
                ok_moves.push(p);
                out.moves.push(Ok(0));
            }
            Err(e) => {
                out.errors.push(e.clone());
                out.moves.push(Err(e));
            }
        }
    }
    let done = edit_lines(doc, &all_edits, opts, source)?;
    for e in &done {
        if !e.success {
            out.errors.push(format!("{:?} → {:?}: {}", e.old, e.new, e.warnings.join("; ")));
        }
    }
    out.edits = done.into_iter().filter(|e| e.rule < edits.len()).collect();
    // what the checker expects: each edited or moved line, on every page it is drawn on
    for e in all_edits.iter() {
        let ln = &lines[&e.line_id];
        for (p, rects) in &ln.placements {
            for r in rects {
                out.expected.push(ExpectLine { page: *p, rect: *r, old: ln.text.clone(), new: e.new.clone() });
            }
        }
    }
    if let Err(e) = relocate::replay(doc, &ok_moves) {
        out.errors.push(e);
    }
    let mut k = 0;
    for r in out.moves.iter_mut() {
        if r.is_ok() {
            let p = &ok_moves[k];
            *r = Ok(p.boxes.len());
            for (page, rect) in &p.boxes {
                out.expect_added.push(ExpectAdded { page: *page, rect: *rect, text: p.line.text.clone(), moved: true });
            }
            k += 1;
        }
    }
    out.added = add_text(doc, new_text, source);
    for (t, r) in new_text.iter().zip(&out.added) {
        match (&r.rect, &r.error) {
            (Some(rect), None) => out.expect_added.push(ExpectAdded { page: t.page, rect: *rect, text: t.text.clone(), moved: false }),
            (_, Some(e)) => out.errors.push(format!("new text {:?}: {e}", t.text)),
            _ => {}
        }
    }
    out.images = crate::graphics::edit_images(doc, image_ops);
    out.graphics = crate::graphics::add_graphics(doc, items);
    for r in out.images.iter().chain(out.graphics.iter()) {
        match &r.error {
            Some(e) => out.errors.push(e.clone()),
            None => {
                out.regions.extend(r.changed.iter().copied());
                for (p, d) in &r.delta {
                    *out.image_delta.entry(*p).or_insert(0) += d;
                }
            }
        }
    }
    Ok(out)
}
