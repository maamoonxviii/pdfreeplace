//! Page tools: reorder, turn, delete, add blank pages, add pages from another
//! PDF, download a selection. Saving rebuilds the document, checked page by page.
use std::collections::HashSet;

use leptos::prelude::*;
use leptos::task::spawn_local;
use protocol::{PageInfo, PlanEntry, Request, Response};

use crate::engine::Engine;
use crate::{PageCanvas, js};

#[derive(Clone, PartialEq)]
struct Item {
    key: u32,
    /// "doc" or the key of an added PDF
    src: String,
    src_doc: u32,
    page: u32,
    rotate: i64,
    info: PageInfo,
    blank: bool,
}

#[component]
pub fn PagesView(doc: u32, pages: Vec<PageInfo>, name: String, on_saved: Callback<(u32, Vec<PageInfo>)>) -> impl IntoView {
    let next = StoredValue::new(1u32);
    let key = move || {
        let k = next.get_value();
        next.set_value(k + 1);
        k
    };
    let initial: Vec<Item> = pages
        .iter()
        .enumerate()
        .map(|(i, p)| Item { key: key(), src: "doc".into(), src_doc: doc, page: i as u32, rotate: 0, info: p.clone(), blank: false })
        .collect();
    let plan = RwSignal::new(initial);
    let sources = RwSignal::new(Vec::<(String, u32)>::new());
    let selected = RwSignal::new(HashSet::<u32>::new());
    let message = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let changed = move || plan.with(|v| v.len() != pages.len() || v.iter().enumerate().any(|(i, it)| it.src != "doc" || it.page != i as u32 || it.rotate != 0 || it.blank));

    let to_entries = move |items: &[Item]| -> Vec<PlanEntry> {
        items
            .iter()
            .map(|it| if it.blank { PlanEntry::Blank { width: it.info.width as f64, height: it.info.height as f64 } } else { PlanEntry::Page { src: it.src.clone(), page: it.page, rotate: it.rotate } })
            .collect()
    };
    let save = move |_| {
        let entries = to_entries(&plan.get_untracked());
        busy.set(true);
        message.set(String::new());
        spawn_local(async move {
            match Engine::get().ask(Request::Pages { doc, plan: entries, sources: sources.get_untracked() }).await {
                Response::Saved(r) if r.ok => {
                    message.set("Pages saved and checked, page by page.".into());
                    on_saved.run((r.out.unwrap(), r.pages.clone()));
                }
                Response::Saved(r) => message.set(
                    r.errors.iter().cloned().chain(r.checks.iter().filter(|c| !c.ok).flat_map(|c| c.details.clone())).collect::<Vec<_>>().join("; "),
                ),
                Response::Error(e) => message.set(e),
                _ => {}
            }
            busy.set(false);
        });
    };
    let download_selected = {
        let name = name.clone();
        move |_| {
            let sel = selected.get_untracked();
            let items: Vec<Item> = plan.get_untracked().into_iter().filter(|it| sel.contains(&it.key)).collect();
            if items.is_empty() {
                message.set("Tick the pages to download first.".into());
                return;
            }
            let entries = to_entries(&items);
            let n = format!("{}-pages.pdf", name.trim_end_matches(".pdf").trim_end_matches(".PDF"));
            busy.set(true);
            spawn_local(async move {
                let engine = Engine::get();
                match engine.ask(Request::Pages { doc, plan: entries, sources: sources.get_untracked() }).await {
                    Response::Saved(r) if r.ok => {
                        let out = r.out.unwrap();
                        if let Response::Bytes(b) = engine.ask(Request::Bytes { doc: out }).await {
                            js::download(&n, &b);
                        }
                        engine.ask(Request::Close { doc: out }).await;
                        message.set(format!("Downloaded {} page{}, checked.", items.len(), if items.len() == 1 { "" } else { "s" }));
                    }
                    Response::Saved(r) => message.set(r.errors.join("; ")),
                    Response::Error(e) => message.set(e),
                    _ => {}
                }
                busy.set(false);
            });
        }
    };
    let add_pdf = move |ev: leptos::ev::Event| {
        let input: web_sys::HtmlInputElement = event_target(&ev);
        let Some(f) = input.files().and_then(|l| l.get(0)) else { return };
        input.set_value("");
        spawn_local(async move {
            let Ok(b) = wasm_bindgen_futures::JsFuture::from(f.array_buffer()).await else { return };
            let bytes = js_sys::Uint8Array::new(&b).to_vec();
            match Engine::get().ask(Request::Open { name: f.name(), bytes, password: None }).await {
                Response::Opened { doc: d, pages: ps, .. } => {
                    let k = format!("a{d}");
                    sources.update(|v| v.push((k.clone(), d)));
                    plan.update(|v| {
                        for (i, p) in ps.into_iter().enumerate() {
                            v.push(Item { key: key(), src: k.clone(), src_doc: d, page: i as u32, rotate: 0, info: p, blank: false });
                        }
                    });
                    message.set(format!("Added the pages of {}.", f.name()));
                }
                Response::NeedsPassword { .. } => message.set("That PDF is locked: unlock it under Passwords first.".into()),
                Response::Error(e) => message.set(e),
                _ => {}
            }
        });
    };
    let add_blank = move |_| {
        let info = plan.with_untracked(|v| v.first().map(|i| i.info.clone())).unwrap_or(PageInfo { width: 595.0, height: 842.0 });
        plan.update(|v| v.push(Item { key: key(), src: "doc".into(), src_doc: doc, page: 0, rotate: 0, info, blank: true }));
    };

    let thumbs = move || {
        let items = plan.get();
        let n = items.len();
        items
            .into_iter()
            .enumerate()
            .map(|(i, it)| {
                let k = it.key;
                let turned = it.rotate % 180 != 0;
                let (w, h) = if turned { (it.info.height, it.info.width) } else { (it.info.width, it.info.height) };
                let shift = move |d: i64| {
                    plan.update(|v| {
                        if let Some(i) = v.iter().position(|x| x.key == k) {
                            let j = (i as i64 + d).clamp(0, v.len() as i64 - 1) as usize;
                            v.swap(i, j);
                        }
                    })
                };
                let turn = move |d: i64| plan.update(|v| if let Some(x) = v.iter_mut().find(|x| x.key == k) { x.rotate = (x.rotate + d).rem_euclid(360); });
                let label = if it.blank { "Blank page".to_string() } else if it.src == "doc" { format!("Page {}", it.page + 1) } else { format!("Added · {}", it.page + 1) };
                let rot = it.rotate;
                view! {
                    <figure class="thumb" class:sel=move || selected.with(|s| s.contains(&k))>
                        <div class="tbox" style=format!("aspect-ratio:{w}/{h}")>
                            {if it.blank {
                                view! { <div class="blankpage"></div> }.into_any()
                            } else {
                                let style = if turned {
                                    format!("position:absolute;left:50%;top:50%;width:{:.4}%;transform:translate(-50%,-50%) rotate({rot}deg)", h / w * 100.0)
                                } else {
                                    format!("position:absolute;inset:0;transform:rotate({rot}deg)")
                                };
                                view! { <div style=style><PageCanvas doc=it.src_doc page=it.page pts=it.info.width /></div> }.into_any()
                            }}
                        </div>
                        <figcaption>
                            <label><input type="checkbox" prop:checked=move || selected.with(|s| s.contains(&k))
                                on:change=move |ev| { let on = event_target_checked(&ev); selected.update(|s| { if on { s.insert(k); } else { s.remove(&k); } }) } />{label}</label>
                        </figcaption>
                        <div class="tbtns">
                            <button aria-label="Turn left" title="Turn left" on:click=move |_| turn(-90)>{crate::icon("M4.5 14a8 8 0 1 0 2.2-8.2L4 8.5M4 4v4.5h4.5")}</button>
                            <button aria-label="Turn right" title="Turn right" on:click=move |_| turn(90)>{crate::icon("M19.5 14a8 8 0 1 1-2.2-8.2L20 8.5M20 4v4.5h-4.5")}</button>
                            <button aria-label="Earlier" title="Earlier" disabled=i == 0 on:click=move |_| shift(-1)>{crate::icon("M15 6l-6 6 6 6")}</button>
                            <button aria-label="Later" title="Later" disabled=i + 1 == n on:click=move |_| shift(1)>{crate::icon("M9 6l6 6-6 6")}</button>
                            <button aria-label="Delete page" title="Delete" disabled=n == 1 on:click=move |_| { plan.update(|v| v.retain(|x| x.key != k)); selected.update(|s| { s.remove(&k); }); }>{crate::icon("M6 6l12 12M18 6L6 18")}</button>
                        </div>
                    </figure>
                }
            })
            .collect_view()
    };
    view! {
        <div class="pagesview">
            <div class="toolbar">
                <button on:click=add_blank>"Add a blank page"</button>
                <label class="button">"Add pages from another PDF"<input type="file" accept="application/pdf,.pdf" class="visually-hidden" on:change=add_pdf /></label>
                <button on:click=download_selected disabled=move || busy.get()>"Download the ticked pages"</button>
                <span class="grow"></span>
                <button class="primary" disabled=move || busy.get() || !changed() on:click=save>{move || if busy.get() { "Checking…" } else { "Save page changes" }}</button>
            </div>
            <p class="status" role="status">{move || message.get()}</p>
            <div class="thumbs">{thumbs}</div>
        </div>
    }
}
