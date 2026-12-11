//! The editor: retype, delete, move, resize and recolour any line, add new
//! text in the document's own fonts. Every save is checked before it becomes
//! a new version; earlier versions stay one click away.
use leptos::prelude::*;
use leptos::task::spawn_local;
use protocol::{DocFontInfo, ImageInfo, ParaInfo, ImageOpSpec, ItemKind, ItemSpec, LineEditSpec, LineInfo, MoveSpec, NewTextSpec, PageInfo, Request, Response};

use crate::engine::Engine;
use crate::{PageCanvas, check_title, js};

#[derive(Clone, PartialEq)]
pub struct EditTarget {
    pub name: String,
    pub doc: u32,
    pub pages: Vec<PageInfo>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Select,
    Paragraph,
    Text,
    Image,
    Sign,
    Draw,
    Line,
    Rect,
    Ellipse,
    Highlight,
    Whiteout,
}

impl Tool {
    fn all() -> [(Tool, &'static str); 11] {
        [
            (Tool::Select, "Select"),
            (Tool::Paragraph, "Paragraph"),
            (Tool::Text, "Text"),
            (Tool::Image, "Image"),
            (Tool::Sign, "Signature"),
            (Tool::Draw, "Draw"),
            (Tool::Line, "Line"),
            (Tool::Rect, "Rectangle"),
            (Tool::Ellipse, "Ellipse"),
            (Tool::Highlight, "Highlight"),
            (Tool::Whiteout, "White-out"),
        ]
    }
    fn draws(self) -> bool {
        !matches!(self, Tool::Select | Tool::Text | Tool::Paragraph)
    }
}

#[derive(Clone, PartialEq)]
struct Picked {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    jpeg: Option<Vec<u8>>,
}

/// SVG for an item in view space (the preview layer)
fn item_svg(i: &ItemSpec) -> String {
    let col = |c: [f64; 3]| hex(c);
    match &i.kind {
        ItemKind::Ink | ItemKind::Line => i
            .points
            .iter()
            .map(|s| {
                let d: Vec<String> = s.iter().enumerate().map(|(k, p)| format!("{}{:.2} {:.2}", if k == 0 { "M" } else { "L" }, p[0], p[1])).collect();
                format!(r#"<path d="{}" fill="none" stroke="{}" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round"/>"#, d.join(" "), col(i.color), i.width)
            })
            .collect(),
        ItemKind::Image { .. } => {
            let r = i.rect.unwrap_or_default();
            format!(r#"<rect x="{}" y="{}" width="{}" height="{}" fill="rgba(31,111,74,.08)" stroke="rgb(31,111,74)" stroke-dasharray="4 3"/><text x="{}" y="{}" font-size="10" fill="rgb(31,111,74)">image</text>"#, r[0], r[1], r[2] - r[0], r[3] - r[1], r[0] + 3.0, r[1] + 11.0)
        }
        kind => {
            let r = i.rect.unwrap_or_default();
            let (fill, stroke, op) = match kind {
                ItemKind::Highlight => (col(i.color), "none".to_string(), i.opacity),
                ItemKind::Whiteout => (col(i.color), "rgb(26,92,255)".to_string(), 1.0),
                _ => (i.fill.map(col).unwrap_or("none".into()), col(i.color), 1.0),
            };
            if matches!(kind, ItemKind::Ellipse) {
                format!(r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" fill="{fill}" fill-opacity="{op}" stroke="{stroke}" stroke-width="{}"/>"#, (r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0, (r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0, i.width)
            } else {
                let sw = if matches!(kind, ItemKind::Whiteout) { 0.5 } else { i.width };
                format!(r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{fill}" fill-opacity="{op}" stroke="{stroke}" stroke-width="{sw}"/>"#, r[0], r[1], r[2] - r[0], r[3] - r[1])
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct Pending {
    line: LineInfo,
    page: u32,
    /// new text (None: unchanged)
    text: Option<String>,
    /// new baseline start, view space (None: where it is)
    at: Option<[f64; 2]>,
    size: Option<f64>,
    color: Option<[f64; 3]>,
}

#[derive(Clone, PartialEq)]
struct NewItem {
    key: u32,
    spec: NewTextSpec,
}

fn hex(c: [f64; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8)
}

fn unhex(s: &str) -> Option<[f64; 3]> {
    let s = s.trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok().map(|x| x as f64 / 255.0);
    Some([v(0)?, v(2)?, v(4)?])
}

fn pct(v: f64, of: f64) -> f64 {
    v / of.max(1e-9) * 100.0
}

#[component]
pub fn Editor(target: EditTarget, on_close: Callback<()>) -> impl IntoView {
    let versions = RwSignal::new(vec![(target.doc, target.pages.clone())]);
    let page = RwSignal::new(0u32);
    let lines = RwSignal::new(Vec::<LineInfo>::new());
    let fonts = RwSignal::new(Vec::<DocFontInfo>::new());
    let pending = RwSignal::new(Vec::<Pending>::new());
    let added = RwSignal::new(Vec::<NewItem>::new());
    let selected = RwSignal::new(None::<String>);
    let tool = RwSignal::new(Tool::Select);
    let new_font = RwSignal::new(String::new());
    let new_size = RwSignal::new(12.0f64);
    let new_color = RwSignal::new([0.0f64, 0.0, 0.0]);
    let busy = RwSignal::new(false);
    let message = RwSignal::new(String::new());
    let report = RwSignal::new(None::<protocol::SaveReport>);
    let next_key = StoredValue::new(1u32);
    let name = target.name.clone();
    let name2 = target.name.clone();
    let pages_mode = RwSignal::new(false);
    let show_changes = RwSignal::new(false);
    let change_boxes = RwSignal::new(protocol::ChangeBoxes::default());
    let images = RwSignal::new(Vec::<ImageInfo>::new());
    let paras = RwSignal::new(Vec::<ParaInfo>::new());
    let sel_para = RwSignal::new(None::<(ParaInfo, String)>);
    let img_ops = RwSignal::new(Vec::<(ImageInfo, Option<[f64; 4]>)>::new());
    let items = RwSignal::new(Vec::<(u32, ItemSpec)>::new());
    let sel_image = RwSignal::new(None::<String>);
    let ink = RwSignal::new([0.1f64, 0.2, 0.6]);
    let line_w = RwSignal::new(2.0f64);
    let filled = RwSignal::new(false);
    let picked = RwSignal::new(None::<Picked>);
    let signature = RwSignal::new(Vec::<Vec<[f64; 2]>>::new());
    let pad_open = RwSignal::new(false);
    let preview = RwSignal::new(None::<ItemSpec>);
    let sketch = StoredValue::new(None::<([f64; 2], Vec<[f64; 2]>)>);

    let current = move || versions.with(|v| v.last().cloned().unwrap());
    let info = move || {
        let (_, pages) = current();
        pages.get(page.get() as usize).cloned().unwrap_or(PageInfo { width: 612.0, height: 792.0 })
    };
    // lines of the shown page, fonts of the current version
    Effect::new(move |_| {
        let (doc, _) = current();
        let p = page.get();
        spawn_local(async move {
            if let Response::Lines(ls) = Engine::get().ask(Request::Lines { doc, page: p }).await {
                lines.set(ls);
            }
        });
    });
    let lib_fonts = RwSignal::new(Vec::<String>::new());
    Effect::new(move |_| {
        let (doc, _) = current();
        spawn_local(async move {
            if let Response::Fonts(list) = Engine::get().ask(Request::ListFonts).await {
                lib_fonts.set(list.into_iter().filter_map(|f| f.names.into_iter().next()).collect());
            }
            if let Response::DocFonts(fs) = Engine::get().ask(Request::DocFonts { doc }).await {
                if !fs.iter().any(|f| f.usable) {
                    if let Some(n) = lib_fonts.get_untracked().first() {
                        if !new_font.get_untracked().starts_with("lib:") {
                            new_font.set(format!("lib:{n}"));
                        }
                    }
                }
                if let Some(f) = fs.iter().find(|f| f.usable) {
                    if new_font.get_untracked().is_empty() || !fs.iter().any(|x| x.key == new_font.get_untracked() && x.usable) {
                        new_font.set(f.key.clone());
                    }
                }
                fonts.set(fs);
            }
        });
    });

    Effect::new(move |_| {
        let (doc, _) = current();
        let p = page.get();
        spawn_local(async move {
            if let Response::Images(v) = Engine::get().ask(Request::Images { doc, page: p }).await {
                images.set(v);
            }
        });
    });

    Effect::new(move |_| {
        let (doc, _) = current();
        let p = page.get();
        if tool.get() != Tool::Paragraph {
            return;
        }
        spawn_local(async move {
            if let Response::Paragraphs(v) = Engine::get().ask(Request::Paragraphs { doc, page: p }).await {
                paras.set(v);
            }
        });
    });
    let save_para = move |_| {
        let Some((p, text)) = sel_para.get_untracked() else { return };
        let others = pending.with_untracked(|v| v.len()) + added.with_untracked(|v| v.len()) + img_ops.with_untracked(|v| v.len()) + items.with_untracked(|v| v.len());
        if others > 0 {
            message.set("Save or discard the other changes first: a paragraph is saved on its own.".into());
            return;
        }
        let (doc, _) = current();
        busy.set(true);
        message.set(String::new());
        spawn_local(async move {
            match Engine::get().ask(Request::SaveParagraph { doc, para_id: p.id.clone(), old: p.text.clone(), new: text }).await {
                Response::Saved(r) => {
                    let r = *r;
                    if let (true, Some(out)) = (r.ok, r.out) {
                        let pages = r.pages.clone();
                        versions.update(|v| v.push((out, pages)));
                        sel_para.set(None);
                        message.set("Paragraph saved and checked. This is now the latest version.".into());
                    }
                    report.set(Some(r));
                }
                Response::Error(e) => message.set(e),
                _ => {}
            }
            busy.set(false);
        });
    };

    Effect::new(move |_| {
        if !show_changes.get() {
            return;
        }
        let (first, n) = versions.with(|v| (v[0].0, v.len()));
        let (doc, pgs) = current();
        let p = page.get();
        if n < 2 || p as usize >= pgs.len() {
            change_boxes.set(Default::default());
            return;
        }
        spawn_local(async move {
            match Engine::get().ask(Request::Changes { before: first, after: doc, page: p }).await {
                Response::Changes(c) => change_boxes.set(c),
                _ => change_boxes.set(Default::default()),
            }
        });
    });

    let pending_of = move |id: &str| pending.with(|v| v.iter().find(|p| p.line.id == id).cloned());
    let update = move |line: LineInfo, f: Box<dyn FnOnce(&mut Pending)>| {
        let p = page.get_untracked();
        pending.update(|v| {
            let i = match v.iter().position(|x| x.line.id == line.id) {
                Some(i) => i,
                None => {
                    v.push(Pending { line: line.clone(), page: p, text: None, at: None, size: None, color: None });
                    v.len() - 1
                }
            };
            f(&mut v[i]);
            let x = &v[i];
            if x.text.as_ref().is_none_or(|t| *t == x.line.text) && x.at.is_none() && x.size.is_none() && x.color.is_none() {
                v.remove(i);
            }
        });
    };
    let count = move || {
        pending.with(|v| v.len()) + added.with(|v| v.iter().filter(|a| !a.spec.text.trim().is_empty()).count()) + img_ops.with(|v| v.len()) + items.with(|v| v.len())
    };

    let save = move |_| {
        let (doc, _) = current();
        let mut edits = Vec::new();
        let mut moves = Vec::new();
        let mut problem = None;
        for p in pending.get_untracked() {
            let moved = p.at.is_some() || p.size.is_some() || p.color.is_some();
            let retyped = p.text.as_ref().is_some_and(|t| *t != p.line.text);
            if moved && retyped {
                problem = Some(format!("“{}” is both retyped and moved: save one, then the other.", p.line.text));
                break;
            }
            if retyped {
                edits.push(LineEditSpec { line_id: p.line.id.clone(), old: p.line.text.clone(), new: p.text.clone().unwrap() });
            } else if moved {
                let at = p.at.unwrap_or(p.line.origin);
                moves.push(MoveSpec { line_id: p.line.id.clone(), old: p.line.text.clone(), page: p.page, x: at[0], y: at[1], size: p.size, color: p.color });
            }
        }
        if let Some(m) = problem {
            message.set(m);
            return;
        }
        let adds: Vec<NewTextSpec> = added.get_untracked().into_iter().map(|a| a.spec).filter(|s| !s.text.trim().is_empty()).collect();
        let iops: Vec<ImageOpSpec> = img_ops.get_untracked().into_iter().map(|(i, to)| ImageOpSpec { id: i.id, to }).collect();
        let its: Vec<ItemSpec> = items.get_untracked().into_iter().map(|(_, i)| i).collect();
        busy.set(true);
        message.set(String::new());
        spawn_local(async move {
            match Engine::get().ask(Request::Save { doc, edits, moves, added: adds, images: iops, items: its }).await {
                Response::Saved(r) => {
                    let r = *r;
                    if let (true, Some(out)) = (r.ok, r.out) {
                        let pages = r.pages.clone();
                        versions.update(|v| v.push((out, pages)));
                        pending.set(vec![]);
                        added.set(vec![]);
                        img_ops.set(vec![]);
                        items.set(vec![]);
                        selected.set(None);
                        sel_image.set(None);
                        let note = if r.warnings.is_empty() { String::new() } else { format!(" Note: {}.", r.warnings.join("; ")) };
                        message.set(format!("Saved and checked. This is now the latest version.{note}"));
                    } else if r.stale {
                        message.set("The page changed since it was shown. Your changes are kept; showing it again.".into());
                    }
                    report.set(Some(r));
                }
                Response::Error(e) => message.set(e),
                _ => {}
            }
            busy.set(false);
        });
    };
    let undo = move |_| {
        if versions.with_untracked(|v| v.len()) > 1 {
            let mut gone = None;
            versions.update(|v| {
                gone = v.pop();
            });
            // the version left behind is no longer needed: free it in the engine
            if let Some((doc, _)) = gone {
                spawn_local(async move {
                    crate::engine::Engine::get().ask(Request::Close { doc }).await;
                });
            }
            pending.set(vec![]);
            added.set(vec![]);
            img_ops.set(vec![]);
            items.set(vec![]);
            report.set(None);
            message.set("Back to the previous version.".into());
        }
    };
    let download = {
        let name = name.clone();
        move |_| {
            let (doc, _) = current();
            let n = format!("{}-edited.pdf", name.trim_end_matches(".pdf").trim_end_matches(".PDF"));
            spawn_local(async move {
                if let Response::Bytes(b) = Engine::get().ask(Request::Bytes { doc }).await {
                    js::download(&n, &b);
                }
            });
        }
    };

    // ── the page ──
    let overlay = NodeRef::<leptos::html::Div>::new();
    let to_points = move |cx: f64, cy: f64| -> Option<[f64; 2]> {
        let el = overlay.get_untracked()?;
        let r = el.get_bounding_client_rect();
        let pi = info();
        Some([(cx - r.left()) / r.width() * pi.width as f64, (cy - r.top()) / r.height() * pi.height as f64])
    };
    let drag = StoredValue::new(None::<(String, f64, f64, [f64; 2])>); // (line, start x, start y, origin)
    let img_drag = StoredValue::new(None::<(ImageInfo, [f64; 2], [f64; 4], bool)>); // (image, start point, start rect, resizing)
    let on_page_click = move |ev: leptos::ev::MouseEvent| {
        if tool.get_untracked() != Tool::Text {
            return;
        }
        let Some(pt) = to_points(ev.client_x() as f64, ev.client_y() as f64) else { return };
        if new_font.get_untracked().is_empty() {
            message.set("This document has no font that can take new text. Add one of your font files on the main screen (Fonts), then use it here.".into());
            return;
        }
        let key = next_key.get_value();
        next_key.set_value(key + 1);
        added.update(|v| {
            v.push(NewItem {
                key,
                spec: NewTextSpec {
                    page: page.get_untracked(),
                    font_key: new_font.get_untracked(),
                    size: new_size.get_untracked(),
                    color: new_color.get_untracked(),
                    x: pt[0],
                    y: pt[1],
                    text: String::new(),
                },
            })
        });
    };

    let line_boxes = move || {
        if tool.get() == Tool::Paragraph {
            return ().into_any();
        }
        let pi = info();
        let (w, h) = (pi.width as f64, pi.height as f64);
        lines
            .get()
            .into_iter()
            .map(|l| {
                let id = l.id.clone();
                let id2 = id.clone();
                let id3 = id.clone();
                let l2 = l.clone();
                let idv = StoredValue::new(id3);
                let state = move || idv.with_value(|i| pending_of(i));
                let sel = {
                    let id = id.clone();
                    move || selected.get().as_deref() == Some(id.as_str())
                };
                let r = l.rect;
                let style = move || {
                    let (dx, dy) = state().and_then(|p| p.at.map(|a| (a[0] - p.line.origin[0], a[1] - p.line.origin[1]))).unwrap_or((0.0, 0.0));
                    format!(
                        "left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%",
                        pct(r[0] + dx, w),
                        pct(r[1] + dy, h),
                        pct(r[2] - r[0], w),
                        pct(r[3] - r[1], h)
                    )
                };
                let cls = move || {
                    let mut c = String::from("lbox");
                    if sel() {
                        c += " selected";
                    }
                    if let Some(p) = state() {
                        if p.text.as_ref().is_some_and(|t| t.is_empty()) {
                            c += " deleted";
                        } else if p.text.is_some() {
                            c += " edited";
                        }
                        if p.at.is_some() || p.size.is_some() || p.color.is_some() {
                            c += " moved";
                        }
                    }
                    c
                };
                view! {
                    <div class=cls style=style title=l.text.clone()
                        on:click=move |ev| { if tool.get_untracked() == Tool::Select { ev.stop_propagation(); sel_image.set(None); selected.set(Some(id.clone())); } }
                        on:pointerdown=move |ev: leptos::ev::PointerEvent| {
                            if tool.get_untracked() != Tool::Select { return; }
                            // pressing on a line selects it, so it can be dragged straight away
                            if selected.get_untracked().as_deref() != Some(id2.as_str()) { sel_image.set(None); selected.set(Some(id2.clone())); }
                            let at = pending_of(&id2).and_then(|p| p.at).unwrap_or(l2.origin);
                            drag.set_value(Some((id2.clone(), ev.client_x() as f64, ev.client_y() as f64, at)));
                            ev.prevent_default();
                        }
                    ></div>
                }
            })
            .collect_view()
            .into_any()
    };
    let on_move = move |ev: leptos::ev::PointerEvent| {
        if let Some((im, a, r, resize)) = img_drag.get_value() {
            let Some(b) = to_points(ev.client_x() as f64, ev.client_y() as f64) else { return };
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let to = if resize {
                // keep proportions: the width leads
                let w = (r[2] - r[0] + dx).max(4.0);
                let k = w / (r[2] - r[0]).max(1e-6);
                [r[0], r[1], r[0] + w, r[1] + (r[3] - r[1]) * k]
            } else {
                [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
            };
            img_ops.update(|v| match v.iter_mut().find(|(i, _)| i.id == im.id) {
                Some(e) => e.1 = Some(to),
                None => v.push((im.clone(), Some(to))),
            });
            return;
        }
        let Some((id, sx, sy, at)) = drag.get_value() else { return };
        let (Some(a), Some(b)) = (to_points(sx, sy), to_points(ev.client_x() as f64, ev.client_y() as f64)) else { return };
        let Some(line) = lines.with_untracked(|v| v.iter().find(|l| l.id == id).cloned()) else { return };
        if pending_of(&id).is_some_and(|p| p.text.is_some()) {
            message.set("This line was retyped: save that first, then move it.".into());
            drag.set_value(None);
            return;
        }
        let to = [at[0] + b[0] - a[0], at[1] + b[1] - a[1]];
        update(line, Box::new(move |p| p.at = Some(to)));
    };
    // drawing tools: press, drag, release
    let shape_of = move |t: Tool, a: [f64; 2], pts: &[[f64; 2]]| -> Option<ItemSpec> {
        let b = *pts.last()?;
        let rect = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
        let base = |kind: ItemKind| ItemSpec {
            kind,
            page: page.get_untracked(),
            rect: Some(rect),
            points: vec![],
            color: ink.get_untracked(),
            width: line_w.get_untracked(),
            fill: None,
            opacity: 1.0,
        };
        Some(match t {
            Tool::Draw => ItemSpec { rect: None, points: vec![std::iter::once(a).chain(pts.iter().copied()).collect()], ..base(ItemKind::Ink) },
            Tool::Line => ItemSpec { rect: None, points: vec![vec![a, b]], ..base(ItemKind::Line) },
            Tool::Rect => ItemSpec { fill: filled.get_untracked().then(|| ink.get_untracked()), ..base(ItemKind::Rect) },
            Tool::Ellipse => ItemSpec { fill: filled.get_untracked().then(|| ink.get_untracked()), ..base(ItemKind::Ellipse) },
            Tool::Highlight => ItemSpec { color: [1.0, 0.9, 0.2], opacity: 0.4, ..base(ItemKind::Highlight) },
            Tool::Whiteout => ItemSpec { color: [1.0, 1.0, 1.0], ..base(ItemKind::Whiteout) },
            Tool::Image => {
                let p = picked.get_untracked()?;
                // keep the picture's proportions: the drag sets the width
                let w = (rect[2] - rect[0]).max(4.0);
                let h = w * p.height as f64 / p.width as f64;
                ItemSpec { rect: Some([rect[0], rect[1], rect[0] + w, rect[1] + h]), ..base(ItemKind::Image { width: p.width, height: p.height, rgba: p.rgba, jpeg: p.jpeg }) }
            }
            Tool::Sign => {
                let sig = signature.get_untracked();
                if sig.is_empty() {
                    return None;
                }
                let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                for p in sig.iter().flatten() {
                    (x0, y0, x1, y1) = (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1]));
                }
                let (sw, sh) = ((x1 - x0).max(1e-6), (y1 - y0).max(1e-6));
                let w = (rect[2] - rect[0]).max(20.0);
                let k = w / sw;
                let strokes = sig.iter().map(|s| s.iter().map(|p| [rect[0] + (p[0] - x0) * k, rect[1] + (p[1] - y0) * k]).collect()).collect();
                ItemSpec { rect: Some([rect[0], rect[1], rect[0] + w, rect[1] + sh * k]), points: strokes, width: (w / 120.0).clamp(0.8, 3.0), ..base(ItemKind::Ink) }
            }
            _ => return None,
        })
    };
    let on_down = move |ev: leptos::ev::PointerEvent| {
        let t = tool.get_untracked();
        if !t.draws() {
            return;
        }
        if t == Tool::Image && picked.with_untracked(|p| p.is_none()) {
            message.set("Choose a picture first (in the bar above), then drag where it goes.".into());
            return;
        }
        if t == Tool::Sign && signature.with_untracked(|s| s.is_empty()) {
            pad_open.set(true);
            return;
        }
        let Some(pt) = to_points(ev.client_x() as f64, ev.client_y() as f64) else { return };
        sketch.set_value(Some((pt, vec![pt])));
        ev.prevent_default();
    };
    let on_draw_move = move |ev: leptos::ev::PointerEvent| {
        let Some((a, mut pts)) = sketch.get_value() else { return };
        let Some(pt) = to_points(ev.client_x() as f64, ev.client_y() as f64) else { return };
        pts.push(pt);
        preview.set(shape_of(tool.get_untracked(), a, &pts));
        sketch.set_value(Some((a, pts)));
    };
    let on_up = move |_| {
        let Some((a, pts)) = sketch.get_value() else { return };
        sketch.set_value(None);
        preview.set(None);
        let t = tool.get_untracked();
        let Some(it) = shape_of(t, a, &pts) else { return };
        let big = match (&it.rect, &it.kind) {
            (Some(r), _) => r[2] - r[0] > 2.0 && r[3] - r[1] > 2.0,
            (None, _) => it.points.iter().flatten().any(|p| (p[0] - a[0]).abs() + (p[1] - a[1]).abs() > 2.0),
        };
        if !big {
            message.set("Drag on the page to draw it.".into());
            return;
        }
        let key = next_key.get_value();
        next_key.set_value(key + 1);
        items.update(|v| v.push((key, it)));
    };
    let end_drag = move |_| {
        drag.set_value(None);
        img_drag.set_value(None);
    };

    let new_items = move || {
        let pi = info();
        let (w, h) = (pi.width as f64, pi.height as f64);
        let p = page.get();
        added
            .get()
            .into_iter()
            .filter(|a| a.spec.page == p)
            .map(|a| {
                let key = a.key;
                let s = a.spec.clone();
                view! {
                    <input class="newtext" type="text" placeholder="Type the new text"
                        style=format!("left:{:.3}%;top:calc({:.3}% - {:.2}em);font-size:{:.2}cqw;color:{}", pct(s.x, w), pct(s.y, h), 0.85, s.size / w * 100.0, hex(s.color))
                        prop:value=s.text.clone()
                        on:click=|ev| ev.stop_propagation()
                        on:input=move |ev| { let v = event_target_value(&ev); added.update(|x| if let Some(i) = x.iter_mut().find(|i| i.key == key) { i.spec.text = v; }) }
                    />
                }
            })
            .collect_view()
    };

    let img_state = move |id: &str| img_ops.with(|v| v.iter().find(|(i, _)| i.id == id).map(|(_, to)| *to));
    let image_boxes = move || {
        let pi = info();
        let (w, h) = (pi.width as f64, pi.height as f64);
        if tool.get() != Tool::Select {
            return ().into_any();
        }
        images
            .get()
            .into_iter()
            .map(|im| {
                let id = im.id.clone();
                let (id2, id3) = (id.clone(), id.clone());
                let im2 = im.clone();
                let rect = move || match img_state(&id3) {
                    Some(Some(r)) => r,
                    _ => im2.rect,
                };
                let deleted = {
                    let id = id.clone();
                    move || img_state(&id) == Some(None)
                };
                let sel = {
                    let id = id.clone();
                    move || sel_image.get().as_deref() == Some(id.as_str())
                };
                let im3 = im.clone();
                view! {
                    <div class="ibox" class:selected=sel class:deleted=deleted
                        style=move || { let r = rect(); format!("left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%", pct(r[0], w), pct(r[1], h), pct(r[2] - r[0], w), pct(r[3] - r[1], h)) }
                        on:click=move |ev| { ev.stop_propagation(); selected.set(None); sel_image.set(Some(id.clone())); }
                        on:pointerdown=move |ev: leptos::ev::PointerEvent| {
                            if sel_image.get_untracked().as_deref() != Some(id2.as_str()) { return; }
                            let Some(a) = to_points(ev.client_x() as f64, ev.client_y() as f64) else { return };
                            let start = match img_state(&id2) { Some(Some(r)) => r, _ => im3.rect };
                            let resize = { let r = ev.target().and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(t).ok()); r.is_some_and(|e| e.class_name().contains("handle")) };
                            img_drag.set_value(Some((im3.clone(), a, start, resize)));
                            ev.prevent_default();
                            ev.stop_propagation();
                        }>
                        <span class="handle" title="Drag to resize"></span>
                    </div>
                }
            })
            .collect_view()
            .into_any()
    };

    // ── side panel for the selected line ──
    let sel_line = move || selected.get().and_then(|id| lines.with(|v| v.iter().find(|l| l.id == id).cloned()));
    let image_panel = move || {
        let id = sel_image.get()?;
        let im = images.with(|v| v.iter().find(|i| i.id == id).cloned())?;
        let (a, b) = (im.clone(), im.clone());
        Some(view! {
            <div class="panel">
                <h3>"Selected image"</h3>
                {(!im.note.is_empty()).then(|| view! { <p class="help">{format!("This image is part of an element drawn in {} places: it changes everywhere.", im.draws)}</p> })}
                <p class="help">"Drag it to move it; drag its corner to resize it."</p>
                <div class="row">
                    <button on:click=move |_| { let a = a.clone(); img_ops.update(|v| { v.retain(|(i, _)| i.id != a.id); v.push((a, None)); }) }>"Delete this image"</button>
                    <button class="link" on:click=move |_| { let id = b.id.clone(); img_ops.update(|v| v.retain(|(i, _)| i.id != id)); }>"Undo changes to it"</button>
                </div>
            </div>
        })
    };
    let panel = move || {
        sel_line().map(|l| {
            let p = pending_of(&l.id);
            let text = p.as_ref().and_then(|p| p.text.clone()).unwrap_or(l.text.clone());
            let size = p.as_ref().and_then(|p| p.size).unwrap_or(l.size);
            let color = p.as_ref().and_then(|p| p.color).unwrap_or(l.color);
            let (l1, l2, l3, l4, l5) = (l.clone(), l.clone(), l.clone(), l.clone(), l.clone());
            view! {
                <div class="panel">
                    <h3>"Selected line"</h3>
                    {(l.pages > 1).then(|| view! { <p class="help">{format!("This text is part of an element drawn on {} pages: changing it changes all of them.", l.pages)}</p> })}
                    <label class="field">"Text"
                        <input type="text" prop:value=text
                            on:input=move |ev| { let v = event_target_value(&ev); update(l1.clone(), Box::new(move |p| p.text = Some(v))); } />
                    </label>
                    <p class="help">{format!("{} · {:.1} pt", if l.font.is_empty() { "font" } else { &l.font }, l.size)}</p>
                    {l.text.chars().any(|c| c.is_control()).then(|| view! {
                        <p class="help note">{format!(
                            "This line has a symbol the PDF doesn't name, so it shows as a gap here. It stays as it is when you save. To see it, add the font {} under Fonts.",
                            if l.font.is_empty() { "this line uses".to_string() } else { l.font.clone() }
                        )}</p>
                    })}
                    <div class="row">
                        <label class="field small">"Size"
                            <input type="number" min="1" max="500" step="0.5" prop:value=format!("{size}")
                                on:change=move |ev| { if let Ok(v) = event_target_value(&ev).parse::<f64>() { let o = l2.size; update(l2.clone(), Box::new(move |p| p.size = (v > 0.0 && (v - o).abs() > 0.001).then_some(v))); } } />
                        </label>
                        <label class="field small">"Colour"
                            <input type="color" prop:value=hex(color)
                                on:input=move |ev| { if let Some(c) = unhex(&event_target_value(&ev)) { let o = l3.color; update(l3.clone(), Box::new(move |p| p.color = (c != o).then_some(c))); } } />
                        </label>
                    </div>
                    <p class="help">"To move it, drag its box on the page."</p>
                    <div class="row">
                        <button on:click=move |_| update(l4.clone(), Box::new(|p| { p.text = Some(String::new()); p.at = None; p.size = None; p.color = None; }))>"Delete this line"</button>
                        <button class="link" on:click=move |_| { let id = l5.id.clone(); pending.update(|v| v.retain(|p| p.line.id != id)); }>"Undo changes to it"</button>
                    </div>
                </div>
            }
        })
    };

    let n_pages = move || current().1.len() as u32;
    view! {
        <section class="editor">
            <header class="edhead">
                <button class="link" on:click=move |_| on_close.run(())>{crate::icon("M15 6l-6 6 6 6")}"Back to the results"</button>
                <h2>{format!("Editing {name}")}</h2>
                <span class="grow"></span>
                <span class="help">{move || { let n = versions.with(|v| v.len()); if n > 1 { format!("Version {n}") } else { "Original".into() } }}</span>
                <button class:on=move || pages_mode.get() on:click=move |_| pages_mode.update(|m| *m = !*m)>{move || if pages_mode.get() { "Back to editing" } else { "Pages" }}</button>
                <label class="check inline"><input type="checkbox" prop:checked=move || show_changes.get() on:change=move |ev| show_changes.set(event_target_checked(&ev)) />" Show changes since the original"</label>
                <button disabled=move || versions.with(|v| v.len() < 2) on:click=undo>"Undo last save"</button>
                <button on:click=download>"Download"</button>
            </header>
            {move || pages_mode.get().then(|| {
                let (doc, pgs) = current();
                let n = name2.clone();
                view! { <crate::pages::PagesView doc=doc pages=pgs name=n on_saved=Callback::new(move |(out, pgs): (u32, Vec<PageInfo>)| { versions.update(|v| v.push((out, pgs))); page.set(0); pages_mode.set(false); message.set("Pages saved and checked. This is now the latest version.".into()); }) /> }
            })}
            <Show when=move || !pages_mode.get()>
            <div class="toolbar" role="toolbar">
                <div class="seg tools">
                    {Tool::all().into_iter().map(|(t, label)| view! {
                        <label><input type="radio" name="tool" prop:checked=move || tool.get() == t on:change=move |_| { tool.set(t); selected.set(None); sel_image.set(None); if t == Tool::Sign && signature.with_untracked(|s| s.is_empty()) { pad_open.set(true); } } /><span>{label}</span></label>
                    }).collect_view()}
                </div>
                <Show when=move || matches!(tool.get(), Tool::Draw | Tool::Line | Tool::Rect | Tool::Ellipse)>
                    <input type="color" aria-label="Colour" prop:value=move || hex(ink.get()) on:input=move |ev| { if let Some(c) = unhex(&event_target_value(&ev)) { ink.set(c) } } />
                    <label class="inline">"Width "<input type="number" min="0.5" max="20" step="0.5" prop:value=move || line_w.get().to_string() on:change=move |ev| { if let Ok(v) = event_target_value(&ev).parse::<f64>() { line_w.set(v) } } /></label>
                    <Show when=move || matches!(tool.get(), Tool::Rect | Tool::Ellipse)>
                        <label class="inline"><input type="checkbox" prop:checked=move || filled.get() on:change=move |ev| filled.set(event_target_checked(&ev)) />" Filled"</label>
                    </Show>
                    <span class="help">"Drag on the page."</span>
                </Show>
                <Show when=move || tool.get() == Tool::Highlight><span class="help">"Drag over what to highlight."</span></Show>
                <Show when=move || tool.get() == Tool::Whiteout><span class="help">"Drag over what to cover. It hides things but doesn't remove them from the file."</span></Show>
                <Show when=move || tool.get() == Tool::Image>
                    <label class="button">"Choose a picture"
                        <input type="file" accept="image/*" class="visually-hidden" on:change=move |ev| {
                            let input: web_sys::HtmlInputElement = event_target(&ev);
                            let Some(f) = input.files().and_then(|l| l.get(0)) else { return };
                            input.set_value("");
                            spawn_local(async move {
                                match js::decode_image(f).await {
                                    Ok(d) => { picked.set(Some(Picked { width: d.width, height: d.height, rgba: d.rgba, jpeg: d.jpeg })); message.set("Now drag on the page where the picture goes.".into()); }
                                    Err(e) => message.set(e),
                                }
                            });
                        } />
                    </label>
                    <span class="help">{move || if picked.with(|p| p.is_some()) { "Drag on the page: the width you drag sets its size." } else { "" }}</span>
                </Show>
                <Show when=move || tool.get() == Tool::Sign>
                    <button on:click=move |_| pad_open.set(true)>{move || if signature.with(|s| s.is_empty()) { "Draw your signature" } else { "Draw it again" }}</button>
                    <span class="help">"Then drag on the page where it goes."</span>
                </Show>
                <Show when=move || tool.get() == Tool::Text>
                    <select aria-label="Font" on:change=move |ev| new_font.set(event_target_value(&ev))>
                        {move || {
                            // two fonts in one file can share a name: number the later ones so they can be told apart
                            let mut seen = std::collections::HashMap::<String, usize>::new();
                            fonts.get().into_iter().map(|f| {
                                let k = f.key.clone();
                                let sel = new_font.get() == f.key;
                                let n = { let c = seen.entry(f.name.clone()).or_default(); *c += 1; *c };
                                let name = if n > 1 { format!("{} ({n})", f.name) } else { f.name.clone() };
                                view! { <option value=k disabled=!f.usable selected=sel title=f.reason.clone()>{if f.usable { name } else { format!("{name} (can't take new text)") }}</option> }
                            }).collect_view()
                        }}
                        {move || (!fonts.get().iter().any(|f| f.usable)).then(|| lib_fonts.get().into_iter().map(|n| {
                            let k = format!("lib:{n}");
                            let sel = new_font.get() == k;
                            view! { <option value=k.clone() selected=sel>{format!("{n} (your font)")}</option> }
                        }).collect_view())}
                    </select>
                    <input type="number" aria-label="Size" min="1" max="500" step="0.5" prop:value=move || new_size.get().to_string()
                        on:change=move |ev| { if let Ok(v) = event_target_value(&ev).parse::<f64>() { new_size.set(v) } } />
                    <input type="color" aria-label="Colour" prop:value=move || hex(new_color.get()) on:input=move |ev| { if let Some(c) = unhex(&event_target_value(&ev)) { new_color.set(c) } } />
                    <span class="help">"Click on the page where the new text starts."</span>
                </Show>
                <span class="grow"></span>
                <Show when=move || { n_pages() > 1 }>
                    <button disabled=move || page.get() == 0 on:click=move |_| { page.update(|p| *p -= 1); selected.set(None); } aria-label="Previous page">{crate::icon("M15 6l-6 6 6 6")}</button>
                    <span>{move || format!("Page {} of {}", page.get() + 1, n_pages())}</span>
                    <button disabled=move || { page.get() + 1 >= n_pages() } on:click=move |_| { page.update(|p| *p += 1); selected.set(None); } aria-label="Next page">{crate::icon("M9 6l6 6-6 6")}</button>
                </Show>
            </div>
            <div class="edbody">
                <div class="edpage">
                    {move || {
                        let (doc, _) = current();
                        let p = page.get();
                        let pi = info();
                        view! {
                            <div class="sheet" class:texttool=move || tool.get() == Tool::Text style=format!("aspect-ratio:{}/{}", pi.width, pi.height)>
                                <PageCanvas doc=doc page=p pts=pi.width />
                                <div class="edlayer" class:drawing=move || tool.get().draws() node_ref=overlay on:click=on_page_click
                                    on:pointerdown=on_down
                                    on:pointermove=move |ev: leptos::ev::PointerEvent| { on_move(ev.clone()); on_draw_move(ev); }
                                    on:pointerup=move |ev| { end_drag(ev); on_up(()); }
                                    on:pointerleave=move |ev| { end_drag(ev); on_up(()); }>
                                    <svg class="drawn" viewBox=format!("0 0 {} {}", pi.width, pi.height) preserveAspectRatio="none"
                                        inner_html=move || {
                                            let p = page.get();
                                            let mut s: String = items.get().iter().filter(|(_, i)| i.page == p).map(|(_, i)| item_svg(i)).collect();
                                            if let Some(i) = preview.get() { s += &item_svg(&i); }
                                            s
                                        }></svg>
                                    {move || show_changes.get().then(|| {
                                        let c = change_boxes.get();
                                        c.added.iter().map(|r| ("added", *r)).chain(c.other.iter().map(|r| ("other", *r))).map(|(cls, r)| view! {
                                            <div class=format!("mark {cls}") style=format!("position:absolute;pointer-events:none;left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%", r[0] * 100.0, r[1] * 100.0, (r[2] - r[0]) * 100.0, (r[3] - r[1]) * 100.0)></div>
                                        }).collect_view()
                                    })}
                                    {image_boxes}
                                    {move || (tool.get() == Tool::Paragraph).then(|| {
                                        let (w, h) = (pi.width as f64, pi.height as f64);
                                        paras.get().into_iter().map(|p| {
                                            let r = p.rect;
                                            let id = p.id.clone();
                                            let sel = move || sel_para.with(|s| s.as_ref().is_some_and(|(x, _)| x.id == id));
                                            view! {
                                                <div class="pbox" class:selected=sel
                                                    style=format!("left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%", pct(r[0] - 2.0, w), pct(r[1] - 2.0, h), pct(r[2] - r[0] + 4.0, w), pct(r[3] - r[1] + 4.0, h))
                                                    on:click=move |ev| { ev.stop_propagation(); let t = p.text.replace('\n', " "); sel_para.set(Some((p.clone(), t))); }></div>
                                            }
                                        }).collect_view()
                                    })}
                                    {line_boxes}
                                    {new_items}
                                </div>
                            </div>
                        }
                    }}
                </div>
                <aside class="edside">
                    {move || (tool.get() == Tool::Paragraph).then(|| view! {
                        <div class="panel">
                            <h3>"Paragraph"</h3>
                            {move || match sel_para.get() {
                                None => view! { <p class="help">"Click a paragraph on the page. It's retyped as a whole and re-wrapped in its own width, every word in its own style. A longer paragraph may only grow into empty space."</p> }.into_any(),
                                Some((p, text)) => view! {
                                    <p class="help">{format!("{} lines, {}", p.lines, match p.align.as_str() { "justify" => "justified", "center" => "centred", "right" => "aligned right", _ => "aligned left" })}</p>
                                    <textarea class="ptext" rows="8" prop:value=text on:input=move |ev| { let v = event_target_value(&ev); sel_para.update(|s| if let Some(x) = s { x.1 = v; }) }></textarea>
                                    <button class="primary wide" disabled=move || busy.get() on:click=save_para>{move || if busy.get() { "Checking…" } else { "Save this paragraph" }}</button>
                                }.into_any(),
                            }}
                        </div>
                    })}
                    {panel}
                    {image_panel}
                    <div class="panel">
                        <h3>{move || match count() { 0 => "No unsaved changes".to_string(), 1 => "1 unsaved change".into(), n => format!("{n} unsaved changes") }}</h3>
                        <button class="primary wide" disabled=move || busy.get() || count() == 0 on:click=save>
                            {move || if busy.get() { "Checking…" } else { "Save changes" }}
                        </button>
                        <button class="link" disabled=move || count() == 0 on:click=move |_| { pending.set(vec![]); added.set(vec![]); img_ops.set(vec![]); items.set(vec![]); }>"Discard unsaved changes"</button>
                        <p class="status" role="status">{move || message.get()}</p>
                        {move || report.get().filter(|r| !r.ok).map(|r| view! {
                            <div class="saveerr">
                                {(!r.missing_fonts.is_empty()).then(|| view! { <p>{format!("This needs the font {} on this device. Add it under Fonts on the main screen.", r.missing_fonts.join(", "))}</p> })}
                                <ul>{r.errors.iter().map(|e| view! { <li>{e.clone()}</li> }).collect_view()}</ul>
                                <ul class="checks">{r.checks.iter().filter(|c| !c.ok).map(|c| view! { <li class="fail">{check_title(&c.name)}<pre>{c.details.join("\n")}</pre></li> }).collect_view()}</ul>
                            </div>
                        })}
                    </div>
                </aside>
            </div>
            </Show>
            <Show when=move || pad_open.get()>
                <SignaturePad on_done=Callback::new(move |s: Vec<Vec<[f64; 2]>>| { if !s.is_empty() { signature.set(s); } pad_open.set(false); }) />
            </Show>
        </section>
    }
}

#[component]
fn SignaturePad(on_done: Callback<Vec<Vec<[f64; 2]>>>) -> impl IntoView {
    let strokes = RwSignal::new(Vec::<Vec<[f64; 2]>>::new());
    let down = StoredValue::new(false);
    let pad = NodeRef::<leptos::html::Div>::new();
    let at = move |ev: &leptos::ev::PointerEvent| -> Option<[f64; 2]> {
        let r = pad.get_untracked()?.get_bounding_client_rect();
        Some([(ev.client_x() as f64 - r.left()) / r.width() * 400.0, (ev.client_y() as f64 - r.top()) / r.height() * 150.0])
    };
    let path = move || {
        strokes
            .get()
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.iter().enumerate().map(|(k, p)| format!("{}{:.1} {:.1}", if k == 0 { "M" } else { "L" }, p[0], p[1])).collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join(" ")
    };
    view! {
        <div class="modal" role="dialog" aria-label="Signature">
            <div class="modalbox">
                <h3>"Draw your signature"</h3>
                <div class="pad" node_ref=pad
                    on:pointerdown=move |ev| { if let Some(p) = at(&ev) { down.set_value(true); strokes.update(|v| v.push(vec![p])); ev.prevent_default(); } }
                    on:pointermove=move |ev| { if down.get_value() { if let Some(p) = at(&ev) { strokes.update(|v| if let Some(s) = v.last_mut() { s.push(p) }); } } }
                    on:pointerup=move |_| down.set_value(false)
                    on:pointerleave=move |_| down.set_value(false)>
                    <svg viewBox="0 0 400 150"><path d=path fill="none" stroke="#1A2433" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" /></svg>
                    <span class="baseline"></span>
                </div>
                <div class="row">
                    <button class="primary" on:click=move |_| on_done.run(strokes.get_untracked().into_iter().filter(|s| s.len() > 1).collect())>"Use this signature"</button>
                    <button on:click=move |_| strokes.set(vec![])>"Clear"</button>
                    <button class="link" on:click=move |_| on_done.run(vec![])>"Cancel"</button>
                </div>
            </div>
        </div>
    }
}
