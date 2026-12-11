//! pdfreeplace: the interface. Everything runs on this device.
mod editor;
mod pages;
mod engine;
mod js;

use std::sync::Arc;

use engine::Engine;
use leptos::prelude::*;
use leptos::task::spawn_local;
use protocol::{Align, ChangeBoxes, Fit, PageInfo, ReplaceReport, Request, Response, RuleSpec, Status};
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, HtmlInputElement, ImageData};

#[derive(Clone)]
struct FileEntry {
    key: u32,
    name: String,
    bytes: Arc<Vec<u8>>,
    password: RwSignal<String>,
    needs_password: RwSignal<bool>,
}

#[derive(Clone, Copy)]
struct RuleRow {
    key: u32,
    find: RwSignal<String>,
    replace: RwSignal<String>,
    word: RwSignal<bool>,
    case: RwSignal<bool>,
    regex: RwSignal<bool>,
}

impl RuleRow {
    fn new(key: u32) -> Self {
        Self {
            key,
            find: RwSignal::new(String::new()),
            replace: RwSignal::new(String::new()),
            word: RwSignal::new(false),
            case: RwSignal::new(false),
            regex: RwSignal::new(false),
        }
    }
}

#[derive(Clone)]
struct Card {
    key: u32,
    name: String,
    before: Option<u32>,
    pages: Vec<PageInfo>,
    report: Option<ReplaceReport>,
    error: Option<String>,
    file_key: u32,
}

#[derive(Clone, Copy)]
struct Form {
    files: RwSignal<Vec<FileEntry>>,
    rules: RwSignal<Vec<RuleRow>>,
    fit: RwSignal<Fit>,
    align: RwSignal<Align>,
    metadata: RwSignal<bool>,
    strict: RwSignal<bool>,
    cards: RwSignal<Vec<Card>>,
    busy: RwSignal<bool>,
    error: RwSignal<String>,
    fonts: RwSignal<Vec<String>>,
    next: StoredValue<u32>,
    editing: RwSignal<Option<editor::EditTarget>>,
}

impl Form {
    fn key(&self) -> u32 {
        self.next.update_value(|n| *n += 1);
        self.next.get_value()
    }

    fn specs(&self) -> Result<Vec<RuleSpec>, String> {
        let specs: Vec<RuleSpec> = self
            .rules
            .get_untracked()
            .iter()
            .filter(|r| !r.find.get_untracked().is_empty())
            .map(|r| RuleSpec {
                find: r.find.get_untracked(),
                replace: r.replace.get_untracked(),
                regex: r.regex.get_untracked(),
                whole_word: r.word.get_untracked(),
                ignore_case: r.case.get_untracked(),
            })
            .collect();
        if specs.is_empty() {
            return Err("Add at least one correction: the text to find, and what to put instead.".into());
        }
        Ok(specs)
    }

    /// Run the corrections on one file; returns its result card.
    async fn run_one(self, f: FileEntry, specs: Vec<RuleSpec>) -> Card {
        let engine = Engine::get();
        let pw = Some(f.password.get_untracked()).filter(|p| !p.is_empty());
        let mut card = Card { key: self.key(), name: f.name.clone(), before: None, pages: vec![], report: None, error: None, file_key: f.key };
        match engine.ask(Request::Open { name: f.name.clone(), bytes: (*f.bytes).clone(), password: pw }).await {
            Response::Opened { doc, pages, .. } => {
                f.needs_password.set(false);
                card.before = Some(doc);
                card.pages = pages;
            }
            Response::NeedsPassword { wrong } => {
                f.needs_password.set(true);
                card.error = Some(if wrong {
                    "That password doesn't open this PDF. Type it again next to the file.".into()
                } else {
                    "This PDF is locked. Type its password next to the file, then apply again.".into()
                });
                return card;
            }
            Response::Error(e) => {
                card.error = Some(e);
                return card;
            }
            _ => {}
        }
        let doc = card.before.unwrap();
        match engine
            .ask(Request::Replace {
                doc,
                rules: specs,
                fit: self.fit.get_untracked(),
                align: self.align.get_untracked(),
                metadata: self.metadata.get_untracked(),
                strict: self.strict.get_untracked(),
            })
            .await
        {
            Response::Replaced(r) => card.report = Some(*r),
            Response::Error(e) => card.error = Some(e),
            _ => {}
        }
        card
    }

    fn apply(self) {
        let specs = match self.specs() {
            Ok(s) => s,
            Err(e) => {
                self.error.set(e);
                return;
            }
        };
        let files = self.files.get_untracked();
        if files.is_empty() {
            self.error.set("Add one or more PDFs first.".into());
            return;
        }
        self.error.set(String::new());
        self.busy.set(true);
        spawn_local(async move {
            let engine = Engine::get();
            for c in self.cards.get_untracked() {
                for d in [c.before, c.report.as_ref().and_then(|r| r.out)].into_iter().flatten() {
                    engine.ask(Request::Close { doc: d }).await;
                }
            }
            self.cards.set(Vec::new());
            for f in files {
                let card = self.run_one(f, specs.clone()).await;
                self.cards.update(|c| c.push(card));
            }
            self.busy.set(false);
        });
    }

    /// Run one file again (after adding a font or a password).
    fn rerun(self, file_key: u32) {
        let Ok(specs) = self.specs() else { return };
        let Some(f) = self.files.get_untracked().into_iter().find(|f| f.key == file_key) else { return };
        self.busy.set(true);
        spawn_local(async move {
            let card = self.run_one(f, specs).await;
            self.cards.update(|cs| {
                if let Some(c) = cs.iter_mut().find(|c| c.file_key == file_key) {
                    *c = card;
                }
            });
            self.busy.set(false);
        });
    }

    async fn add_fonts(self, fonts: Vec<Vec<u8>>, keep: bool) -> usize {
        if keep {
            for f in &fonts {
                js::store_font(f).await;
            }
        }
        let n = fonts.len();
        if let Response::Fonts(list) = Engine::get().ask(Request::AddFonts { fonts }).await {
            self.fonts.set(list.into_iter().filter_map(|f| f.names.into_iter().next()).collect());
        }
        n
    }
}

#[component]
fn App() -> impl IntoView {
    let form = Form {
        files: RwSignal::new(Vec::new()),
        rules: RwSignal::new(vec![RuleRow::new(1)]),
        fit: RwSignal::new(Fit::Flow),
        align: RwSignal::new(Align::Left),
        metadata: RwSignal::new(true),
        strict: RwSignal::new(false),
        cards: RwSignal::new(Vec::new()),
        busy: RwSignal::new(false),
        error: RwSignal::new(String::new()),
        fonts: RwSignal::new(Vec::new()),
        next: StoredValue::new(10),
        editing: RwSignal::new(None),
    };
    provide_context(form);
    // on a narrow screen the editor opens below the side panel: bring it into view
    Effect::new(move |_| {
        if form.editing.with(|e| e.is_some()) {
            set_timeout(|| {
                if let Some(m) = document().query_selector("main").ok().flatten() {
                    let top = m.get_bounding_client_rect().top();
                    if top > window().inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(800.0) * 0.5 {
                        window().scroll_to_with_x_and_y(0.0, window().scroll_y().unwrap_or(0.0) + top - 70.0);
                    }
                }
            }, std::time::Duration::from_millis(50));
        }
    });
    // fonts kept on this device from earlier visits
    spawn_local(async move {
        let stored = js::stored_fonts().await;
        form.add_fonts(stored, false).await;
    });

    let dark = RwSignal::new(document().document_element().and_then(|e| e.get_attribute("data-theme")).as_deref() != Some("light"));
    let toggle_theme = move |_| {
        let d = !dark.get_untracked();
        dark.set(d);
        let t = if d { "dark" } else { "light" };
        if let Some(e) = document().document_element() {
            let _ = e.set_attribute("data-theme", t);
        }
        if let Ok(Some(ls)) = window().local_storage() {
            let _ = ls.set_item("theme", t);
        }
    };
    const SITE: &str = "https://maamoonmara.com/";
    const SOURCE: &str = "https://github.com/maamoonxviii/pdfreeplace";
    view! {
        <header class="appbar">
            <div class="wrap">
                <div class="brand">
                    <h1><a class="wordmark" href="./">"pdfreeplace"<span class="dot">"."</span></a></h1>
                    <span class="private" title="Your PDFs are opened and changed right here in your browser. They are never sent to any server.">
                        <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true" focusable="false"><rect x="3" y="7" width="10" height="7.5" rx="1.6" fill="currentColor"/><path d="M5.2 7V5.2a2.8 2.8 0 0 1 5.6 0V7" fill="none" stroke="currentColor" stroke-width="1.6"/></svg>
                        <span class="long">"Your PDFs are never uploaded"</span><span class="short">"Never uploaded"</span>
                    </span>
                </div>
                <span class="grow"></span>
                <a class="byline" href=SITE><span class="by">"by "</span><b>"maamoon mara"</b></a>
                <a class="iconlink" href=SOURCE aria-label="Source code on GitHub" title="Source code on GitHub">
                    <svg viewBox="0 0 16 16" width="18" height="18" aria-hidden="true" focusable="false"><path fill="currentColor" d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z"/></svg>
                </a>
                <button id="themeBtn" on:click=toggle_theme aria-label=move || if dark.get() { "Light theme" } else { "Dark theme" }>
                    <svg class="theme-ic" viewBox="0 0 24 24" width="18" height="18" aria-hidden="true" focusable="false"><circle cx="12" cy="12" r="8.25" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M12 3.75a8.25 8.25 0 0 1 0 16.5z" fill="currentColor"/></svg>
                </button>
            </div>
        </header>
        <div class="layout">
            <aside>
                <Files />
                <Rules />
                <FitOptions />
                <FontsPanel />
                <PasswordsPanel />
                <MoreOptions />
                <button class="primary wide" disabled=move || form.busy.get() on:click=move |_| form.apply()>
                    {move || if form.busy.get() { "Working…" } else { "Apply corrections" }}
                </button>
                <p class="formerror" role="alert">{move || form.error.get()}</p>
            </aside>
            <main aria-live="polite">
                {move || form.editing.get().map(|t| view! { <editor::Editor target=t on_close=Callback::new(move |_| form.editing.set(None)) /> })}
                <Show when=move || form.editing.get().is_none()>
                <Show
                    when=move || !form.cards.get().is_empty()
                    fallback=|| view! {
                        <div class="empty">
                            <h3>"Change text in a PDF and keep everything else exactly as it was"<span class="dot">"."</span></h3>
                            <p class="lead">"Fix a date, a name, a price or a typo across one PDF or many. The new text is written in the document's own font, at the same size, colour and spacing, so it matches the rest of the page."</p>
                            <ol class="how">
                                <li><b>"Add your PDFs"</b><span>"On the left. You can add as many as you like."</span></li>
                                <li><b>"Write what to change"</b><span>"For example 2024 → 2025. Every place it appears is corrected."</span></li>
                                <li><b>"Apply, check, download"</b><span>"Each file is read back and compared with the original before you get it. You'll see the page before and after, with every change marked."</span></li>
                            </ol>
                            <p class="note">"Need to move a line, sign, add a picture or rearrange pages? Add a PDF and choose "<b>"Edit"</b>" next to it."</p>
                            <p class="note">"Nothing is uploaded: your PDFs are opened and changed right here in your browser, on your own computer or phone."</p>
                        </div>
                    }
                >
                    {move || {
                        let ok: Vec<(String, u32)> = form.cards.get().into_iter().filter_map(|c| {
                            let out = c.report.as_ref().filter(|r| r.status == Status::Ok).and_then(|r| r.out)?;
                            Some((format!("{}-corrected.pdf", c.name.trim_end_matches(".pdf").trim_end_matches(".PDF")), out))
                        }).collect();
                        (ok.len() > 1).then(|| {
                            let n = ok.len();
                            view! {
                                <div class="allbar">
                                    <button class="primary" on:click=move |_| {
                                        let ok = ok.clone();
                                        spawn_local(async move {
                                            let (mut names, mut files) = (Vec::new(), Vec::new());
                                            for (name, doc) in ok {
                                                if let Response::Bytes(b) = Engine::get().ask(Request::Bytes { doc }).await {
                                                    names.push(name);
                                                    files.push(js_sys::Uint8Array::from(b.as_slice()));
                                                }
                                            }
                                            js::download_zip("corrected.zip", names, files);
                                        });
                                    }>{format!("Download all {n} (zip)")}</button>
                                </div>
                            }
                        })
                    }}
                    <For each=move || form.cards.get() key=|c| c.key children=move |c| view! { <ResultCard card=c /> } />
                </Show>
                </Show>
            </main>
        </div>
        <footer class="foot">
            <span>"Free and open source. Your PDFs and fonts are opened and changed right here in your browser and are never uploaded to any server."</span>
            <span><a href=SOURCE>"Source"</a>" · "<a href="licenses.txt">"Licences"</a>" · Made by "<a href=SITE>"maamoon mara"</a></span>
        </footer>
    }
}

#[component]
fn Files() -> impl IntoView {
    let form = expect_context::<Form>();
    let add = move |files: Vec<web_sys::File>| {
        spawn_local(async move {
            for file in files {
                if let Ok(b) = wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                    let entry = FileEntry {
                        key: form.key(),
                        name: file.name(),
                        bytes: Arc::new(js_sys::Uint8Array::new(&b).to_vec()),
                        password: RwSignal::new(String::new()),
                        needs_password: RwSignal::new(false),
                    };
                    // a locked file asks for its password straight away, not after the first apply
                    let (needs, bytes, name) = (entry.needs_password, entry.bytes.clone(), entry.name.clone());
                    form.files.update(|v| v.push(entry));
                    match Engine::get().ask(Request::Open { name, bytes: (*bytes).clone(), password: None }).await {
                        Response::Opened { doc, .. } => { Engine::get().ask(Request::Close { doc }).await; }
                        Response::NeedsPassword { .. } => needs.set(true),
                        _ => {}
                    }
                }
            }
        });
    };
    let on_files = move |ev: leptos::ev::Event| {
        let input: HtmlInputElement = event_target(&ev);
        let Some(list) = input.files() else { return };
        let files: Vec<web_sys::File> = (0..list.length()).filter_map(|i| list.get(i)).collect();
        input.set_value("");
        add(files);
    };
    let over = RwSignal::new(false);
    let on_drop = move |ev: leptos::ev::DragEvent| {
        ev.prevent_default();
        over.set(false);
        let Some(list) = ev.data_transfer().and_then(|d| d.files()) else { return };
        let files: Vec<web_sys::File> = (0..list.length())
            .filter_map(|i| list.get(i))
            .filter(|f| f.name().to_lowercase().ends_with(".pdf") || f.type_() == "application/pdf")
            .collect();
        add(files);
    };
    view! {
        <section>
            <h2>"Files"</h2>
            <label class="drop" class:over=move || over.get()
                on:dragover=move |ev: leptos::ev::DragEvent| { ev.prevent_default(); over.set(true); }
                on:dragleave=move |_| over.set(false)
                on:drop=on_drop>
                <input type="file" accept="application/pdf,.pdf" multiple on:change=on_files class="visually-hidden" />
                <span class="plus" aria-hidden="true">
                    <svg viewBox="0 0 24 24" width="20" height="20"><path d="M12 5v14M5 12h14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>
                </span>
                <span class="droptext">
                    <b>"Add PDFs"</b>
                    <small>"Click to choose, or drop them here. They're opened in this browser, never uploaded."</small>
                </span>
            </label>
            <ul class="filelist">
                <For each=move || form.files.get() key=|f| f.key children=move |f| {
                    let key = f.key;
                    let pw = f.password;
                    let needs = f.needs_password;
                    view! {
                        <li>
                            <span class="fname">{f.name.clone()}</span>
                            <button class="link" on:click={
                                let f = f.clone();
                                move |_| {
                                    let f = f.clone();
                                    spawn_local(async move {
                                        let pw = Some(f.password.get_untracked()).filter(|p| !p.is_empty());
                                        match Engine::get().ask(Request::Open { name: f.name.clone(), bytes: (*f.bytes).clone(), password: pw }).await {
                                            Response::Opened { doc, pages, .. } => form.editing.set(Some(editor::EditTarget { name: f.name.clone(), doc, pages })),
                                            Response::NeedsPassword { .. } => { f.needs_password.set(true); form.error.set(format!("{} is locked: type its password next to it.", f.name)); }
                                            Response::Error(e) => form.error.set(e),
                                            _ => {}
                                        }
                                    });
                                }
                            }>"Edit"</button>
                            <button class="link" aria-label="Remove this file" on:click=move |_| form.files.update(|v| v.retain(|x| x.key != key))>"Remove"</button>
                            <Show when=move || needs.get()>
                                <input type="password" class="pw" placeholder="Its password" aria-label="Password for this file"
                                    prop:value=move || pw.get() on:input=move |ev| pw.set(event_target_value(&ev)) />
                            </Show>
                        </li>
                    }
                } />
            </ul>
        </section>
    }
}

#[component]
fn Rules() -> impl IntoView {
    let form = expect_context::<Form>();
    view! {
        <section>
            <h2>"Corrections"</h2>
            <p class="help">"Every correction is applied everywhere it appears, all at once."</p>
            <For each=move || form.rules.get() key=|r| r.key children=move |r| {
                let key = r.key;
                view! {
                    <div class="rule">
                        <div class="pair">
                            <input type="text" placeholder="Find" aria-label="Find" prop:value=move || r.find.get() on:input=move |ev| r.find.set(event_target_value(&ev)) />
                            <span class="arrow" aria-hidden="true">{crate::icon("M5 12h14M13 6l6 6-6 6")}</span>
                            <input type="text" placeholder="Replace with" aria-label="Replace with" prop:value=move || r.replace.get() on:input=move |ev| r.replace.set(event_target_value(&ev)) />
                            <button class="iconbtn" aria-label="Remove this correction" title="Remove" on:click=move |_| form.rules.update(|v| v.retain(|x| x.key != key))>{crate::icon("M6 6l12 12M18 6L6 18")}</button>
                        </div>
                        <div class="flags">
                            <label><input type="checkbox" prop:checked=move || r.word.get() on:change=move |ev| r.word.set(event_target_checked(&ev)) />" Whole words only"</label>
                            <label><input type="checkbox" prop:checked=move || r.case.get() on:change=move |ev| r.case.set(event_target_checked(&ev)) />" Ignore capitals"</label>
                            <label><input type="checkbox" prop:checked=move || r.regex.get() on:change=move |ev| r.regex.set(event_target_checked(&ev)) />" Pattern (regex)"</label>
                        </div>
                    </div>
                }
            } />
            <button on:click=move |_| { let k = form.key(); form.rules.update(|v| v.push(RuleRow::new(k))) }>"Add a correction"</button>
        </section>
    }
}

#[component]
fn FitOptions() -> impl IntoView {
    let form = expect_context::<Form>();
    let fit = |v: Fit, title: &'static str, help: &'static str| {
        view! {
            <label class="choice">
                <input type="radio" name="fit" prop:checked=move || form.fit.get() == v on:change=move |_| form.fit.set(v) />
                {title}<small>{help}</small>
            </label>
        }
    };
    let align = |v: Align, title: &'static str| {
        view! { <label><input type="radio" name="align" prop:checked=move || form.align.get() == v on:change=move |_| form.align.set(v) /><span>{title}</span></label> }
    };
    view! {
        <section>
            <details class="opts">
                <summary>"When the new text is longer or shorter"</summary>
                <fieldset>
                    {fit(Fit::Flow, "Let the line follow", "The rest of the same line moves, as in a word processor. Text placed separately stays put.")}
                    {fit(Fit::Keep, "Keep everything else in place", "Nothing after the change moves. A shorter word leaves a gap.")}
                    {fit(Fit::Squeeze, "Squeeze to the old width", "The letters are narrowed or widened to fit. Changes how they look.")}
                </fieldset>
                <fieldset>
                    <legend>"Line up the new text with the old text's"</legend>
                    <div class="seg" role="radiogroup">
                        {align(Align::Left, "Left edge")}
                        {align(Align::Center, "Centre")}
                        {align(Align::Right, "Right edge")}
                    </div>
                    <p class="help">"Use right edge for numbers in right-aligned columns."</p>
                </fieldset>
            </details>
        </section>
    }
}

#[component]
fn FontsPanel() -> impl IntoView {
    let form = expect_context::<Form>();
    let msg = RwSignal::new(String::new());
    let on_fonts = move |ev: leptos::ev::Event| {
        let input: HtmlInputElement = event_target(&ev);
        let Some(list) = input.files() else { return };
        let files: Vec<web_sys::File> = (0..list.length()).filter_map(|i| list.get(i)).collect();
        input.set_value("");
        spawn_local(async move {
            let mut data = Vec::new();
            for file in files {
                if let Ok(b) = wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
                    data.push(js_sys::Uint8Array::new(&b).to_vec());
                }
            }
            let before = form.fonts.get_untracked().len();
            form.add_fonts(data, true).await;
            let added = form.fonts.get_untracked().len() - before;
            msg.set(if added == 0 { "Those files aren't fonts this page can read.".into() } else { String::new() });
        });
    };
    let forget = move |_| {
        spawn_local(async move {
            js::forget_fonts().await;
            let _ = window().location().reload();
        })
    };
    view! {
        <section>
            <details class="opts">
                <summary>"Fonts"</summary>
                <p class="help">"When a new letter isn't in a PDF, it's copied from the same font here, and only after its shape is checked against the letters already in the PDF. Fonts you add stay on this device."</p>
                <label class="button">
                    <input type="file" accept=".ttf,.otf" multiple class="visually-hidden" on:change=on_fonts />"Add font files"
                </label>
                <p class="formerror" role="alert">{move || msg.get()}</p>
                <ul class="filelist">
                    <For each=move || form.fonts.get() key=|n| n.clone() children=|n| view! { <li>{n}</li> } />
                </ul>
                <Show when=move || !form.fonts.get().is_empty()>
                    <button class="link" on:click=forget>"Remove all fonts from this device"</button>
                </Show>
            </details>
        </section>
    }
}

#[component]
fn PasswordsPanel() -> impl IntoView {
    let file = RwSignal::new(None::<(String, Arc<Vec<u8>>)>);
    let info = RwSignal::new(None::<protocol::SecurityInfo>);
    let current = RwSignal::new(String::new());
    let protect = RwSignal::new(false);
    let new1 = RwSignal::new(String::new());
    let new2 = RwSignal::new(String::new());
    let (print, copy, edit) = (RwSignal::new(true), RwSignal::new(true), RwSignal::new(true));
    let msg = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let on_file = move |ev: leptos::ev::Event| {
        let input: HtmlInputElement = event_target(&ev);
        let Some(f) = input.files().and_then(|l| l.get(0)) else { return };
        input.set_value("");
        spawn_local(async move {
            let Ok(b) = wasm_bindgen_futures::JsFuture::from(f.array_buffer()).await else { return };
            let bytes = Arc::new(js_sys::Uint8Array::new(&b).to_vec());
            msg.set(String::new());
            if let Response::Security(i) = Engine::get().ask(Request::Inspect { bytes: (*bytes).clone(), password: None }).await {
                info.set(Some(i));
            }
            file.set(Some((f.name(), bytes)));
        });
    };
    let status = move || {
        info.get().map(|i| {
            if !i.encrypted {
                "This file has no password and no limits.".to_string()
            } else if i.needs_password {
                "This file needs a password to open.".to_string()
            } else if i.restrictions.is_empty() {
                format!("This file is encrypted ({}), without limits.", i.method.unwrap_or_default())
            } else {
                format!("This file opens without a password but doesn't allow: {}.", i.restrictions.join(", "))
            }
        })
    };
    let go = move |_| {
        let Some((name, bytes)) = file.get_untracked() else { return };
        let cur = Some(current.get_untracked()).filter(|p| !p.is_empty());
        let stem = name.trim_end_matches(".pdf").trim_end_matches(".PDF").to_string();
        let req = if protect.get_untracked() {
            if new1.get_untracked().is_empty() || new1.get_untracked() != new2.get_untracked() {
                msg.set("Type the same new password twice.".into());
                return;
            }
            Request::Protect { bytes: (*bytes).clone(), current: cur, new_password: new1.get_untracked(), allow_print: print.get_untracked(), allow_copy: copy.get_untracked(), allow_edit: edit.get_untracked() }
        } else {
            Request::Unlock { bytes: (*bytes).clone(), password: cur }
        };
        let out_name = format!("{stem}-{}.pdf", if protect.get_untracked() { "protected" } else { "unlocked" });
        busy.set(true);
        spawn_local(async move {
            match Engine::get().ask(req).await {
                Response::Bytes(b) => {
                    js::download(&out_name, &b);
                    msg.set("Done: the new file was checked to be the same document, page for page.".into());
                }
                Response::Error(e) => msg.set(e),
                _ => {}
            }
            busy.set(false);
        });
    };
    view! {
        <section>
            <details class="opts">
                <summary>"Passwords"</summary>
                <p class="help">"Remove a password you know, add or change one, or take away \"no printing / no editing\" limits. Passwords are never guessed. The new file is checked to be the same document, page for page."</p>
                <label class="button"><input type="file" accept="application/pdf,.pdf" class="visually-hidden" on:change=on_file />"Choose a PDF"</label>
                <p class="help">{move || file.get().map(|(n, _)| n).unwrap_or_default()}" "{status}</p>
                <Show when=move || file.get().is_some()>
                    <label class="field">"Its current password (if it has one)"<input type="password" class="pw" autocomplete="off" prop:value=move || current.get() on:input=move |ev| current.set(event_target_value(&ev)) /></label>
                    <label class="choice"><input type="radio" name="pwact" prop:checked=move || !protect.get() on:change=move |_| protect.set(false) />
                        "Remove the password and limits"<small>"The new file opens without a password, with nothing restricted."</small></label>
                    <label class="choice"><input type="radio" name="pwact" prop:checked=move || protect.get() on:change=move |_| protect.set(true) />
                        "Add or change the password"<small>"The new file needs the new password to open."</small></label>
                    <Show when=move || protect.get()>
                        <label class="field">"New password"<input type="password" class="pw" autocomplete="new-password" prop:value=move || new1.get() on:input=move |ev| new1.set(event_target_value(&ev)) /></label>
                        <label class="field">"New password again"<input type="password" class="pw" autocomplete="new-password" prop:value=move || new2.get() on:input=move |ev| new2.set(event_target_value(&ev)) /></label>
                        <label class="check"><input type="checkbox" prop:checked=move || print.get() on:change=move |ev| print.set(event_target_checked(&ev)) /><span>"Allow printing"</span></label>
                        <label class="check"><input type="checkbox" prop:checked=move || copy.get() on:change=move |ev| copy.set(event_target_checked(&ev)) /><span>"Allow copying text"</span></label>
                        <label class="check"><input type="checkbox" prop:checked=move || edit.get() on:change=move |ev| edit.set(event_target_checked(&ev)) /><span>"Allow editing"</span></label>
                    </Show>
                    <button class="primary" disabled=move || busy.get() on:click=go>"Make the new file"</button>
                </Show>
                <p class="status" role="status">{move || msg.get()}</p>
            </details>
        </section>
    }
}

#[component]
fn MoreOptions() -> impl IntoView {
    let form = expect_context::<Form>();
    view! {
        <section>
            <details class="opts">
                <summary>"More options"</summary>
                <fieldset>
                    <label class="check"><input type="checkbox" prop:checked=move || form.metadata.get() on:change=move |ev| form.metadata.set(event_target_checked(&ev)) />
                        <span>"Also correct the document title and properties"</span></label>
                    <label class="check"><input type="checkbox" prop:checked=move || form.strict.get() on:change=move |ev| form.strict.set(event_target_checked(&ev)) />
                        <span>"Only accept perfect results"<small>"Rejects a file if anything had to be approximated, such as text squeezed to fit."</small></span></label>
                </fieldset>
            </details>
        </section>
    }
}

pub(crate) fn check_title(name: &str) -> &'static str {
    match name {
        "structure" => "Pages, images, links and comments unchanged",
        "text" => "Text is exactly the original with your corrections",
        "collateral" => "Nothing else on the pages changed",
        "overlap" => "No letters run into each other",
        "glyphs" => "Every new letter is drawn, in the original font",
        _ => "Check",
    }
}

#[component]
fn ResultCard(card: Card) -> impl IntoView {
    let form = expect_context::<Form>();
    let file_key = card.file_key;
    let name = card.name.clone();
    let (headline, cls) = match (&card.error, &card.report) {
        (Some(_), _) => ("Not changed".to_string(), "bad"),
        (None, Some(r)) => match r.status {
            Status::Ok => (
                format!("{} change{} made and checked", r.edits.len(), if r.edits.len() == 1 { "" } else { "s" }),
                "good",
            ),
            Status::NoMatch => ("Nothing to change: none of the text was found".into(), "none"),
            Status::Failed => ("Not changed: this file didn't pass".into(), "bad"),
        },
        _ => (String::new(), "none"),
    };
    let report = card.report.clone();
    let missing = report.as_ref().map(|r| r.missing_fonts.clone()).unwrap_or_default();
    let out = report.as_ref().and_then(|r| r.out);
    let dl_name = format!("{}-corrected.pdf", name.trim_end_matches(".pdf").trim_end_matches(".PDF"));
    let download = move |_| {
        let dl_name = dl_name.clone();
        if let Some(doc) = out {
            spawn_local(async move {
                if let Response::Bytes(b) = Engine::get().ask(Request::Bytes { doc }).await {
                    js::download(&dl_name, &b);
                }
            });
        }
    };
    let font_msg = RwSignal::new(String::new());
    let use_installed = {
        let missing = missing.clone();
        move |_| {
            let missing = missing.clone();
            spawn_local(async move {
                match js::installed_fonts(missing).await {
                    Ok(found) if !found.is_empty() => {
                        form.add_fonts(found, false).await;
                        form.rerun(file_key);
                    }
                    Ok(_) => font_msg.set("That font isn't installed on this computer either. Add its font file instead.".into()),
                    Err(e) => font_msg.set(format!("The browser didn't allow reading installed fonts ({e}).")),
                }
            });
        }
    };
    view! {
        <article class=format!("card {cls}")>
            <header class="cardhead">
                <h3>{name.clone()}</h3>
                <p class="headline">{headline}</p>
                {out.map(|doc| {
                    let t = editor::EditTarget { name: name.clone(), doc, pages: report.as_ref().map(|r| r.pages.clone()).unwrap_or_default() };
                    view! { <button on:click=move |_| form.editing.set(Some(t.clone()))>"Edit this result"</button> }
                })}
                {out.map(|_| view! { <button class="primary" on:click=download>"Download"</button> })}
            </header>
            {card.error.clone().map(|e| view! { <p class="formerror">{e}</p> })}
            {report.as_ref().and_then(|r| r.unverified).map(|doc| {
                let n = format!("{}-unverified.pdf", name.trim_end_matches(".pdf").trim_end_matches(".PDF"));
                view! {
                    <p class="help">"The changed file didn't pass every check, so it isn't offered as the result. You can still look at it:"
                        " "<button class="link" on:click=move |_| { let n = n.clone(); spawn_local(async move { if let Response::Bytes(b) = Engine::get().ask(Request::Bytes { doc }).await { js::download(&n, &b); } }); }>"Download the unverified version to inspect"</button>
                    </p>
                }
            })}
            {(!missing.is_empty()).then(|| view! {
                <div class="needfont">
                    <p>{format!("This file needs the font {} to draw the new letters, and it isn't on this device yet.", missing.join(", "))}</p>
                    <p class="help">"Add its font file under Fonts (left), then apply again."</p>
                    {js::can_use_installed_fonts().then(|| view! { <button on:click=use_installed.clone()>"Use the one installed on this computer"</button> })}
                    <p class="formerror">{move || font_msg.get()}</p>
                </div>
            })}
            {report.clone().map(|r| {
                let errors = r.errors.clone();
                let meta = r.metadata.clone();
                let n_err = errors.len();
                let fonts_only = !r.missing_fonts.is_empty();
                view! {
                    {(!errors.is_empty()).then(|| view! {
                        <details class="errors" open=!fonts_only>
                            <summary>{if n_err == 1 { "1 place couldn't be changed".to_string() } else { format!("{n_err} places couldn't be changed") }}</summary>
                            <ul>{errors.into_iter().map(|e| view! { <li>{e}</li> }).collect_view()}</ul>
                        </details>
                    })}
                    {(!meta.is_empty()).then(|| view! {
                        <p class="help">{format!("Also updated: {}", meta.iter().map(|m| m.0.clone()).collect::<Vec<_>>().join(", "))}</p>
                    })}
                    {(!r.checks.is_empty() && !fonts_only).then(|| view! {
                        <ul class="checks">
                            {r.checks.iter().map(|c| {
                                let ok = c.ok;
                                let details = c.details.join("\n");
                                view! {
                                    <li class=if ok { "ok" } else { "fail" }>
                                        <span class="mark" aria-hidden="true">{if ok { crate::icon("M5 12.5l4.5 4.5L19 7.5") } else { crate::icon("M6 6l12 12M18 6L6 18") }}</span>
                                        {check_title(&c.name)}
                                        {(!ok).then(|| view! { <pre>{details}</pre> })}
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    })}
                }
            })}
            {match (card.before, out) {
                (Some(b), Some(a)) => Some(view! { <Compare before=b after=a pages=card.pages.clone() /> }),
                _ => None,
            }}
        </article>
    }
}

#[component]
fn Compare(before: u32, after: u32, pages: Vec<PageInfo>) -> impl IntoView {
    let page = RwSignal::new(0u32);
    let show = RwSignal::new(true);
    let boxes = RwSignal::new(ChangeBoxes::default());
    let n = pages.len() as u32;
    let pages = StoredValue::new(pages);
    Effect::new(move |_| {
        let p = page.get();
        spawn_local(async move {
            if let Response::Changes(c) = Engine::get().ask(Request::Changes { before, after, page: p }).await {
                boxes.set(c);
            }
        });
    });
    let overlay = move |which: &'static str| {
        move || {
            if !show.get() {
                return Vec::new();
            }
            let b = boxes.get();
            let mut v: Vec<(&'static str, [f64; 4])> = Vec::new();
            if which == "before" {
                v.extend(b.removed.iter().map(|r| ("removed", *r)));
            } else {
                v.extend(b.added.iter().map(|r| ("added", *r)));
                v.extend(b.other.iter().map(|r| ("other", *r)));
            }
            v.into_iter()
                .map(|(cls, r)| {
                    view! {
                        <div class=format!("mark {cls}") style=format!(
                            "left:{:.3}%;top:{:.3}%;width:{:.3}%;height:{:.3}%",
                            r[0] * 100.0, r[1] * 100.0, (r[2] - r[0]) * 100.0, (r[3] - r[1]) * 100.0
                        )></div>
                    }
                })
                .collect_view()
        }
    };
    view! {
        <div class="compare">
            <div class="cmpbar">
                <label class="check"><input type="checkbox" prop:checked=move || show.get() on:change=move |ev| show.set(event_target_checked(&ev)) />
                    <span>"Show changes"</span></label>
                <Show when=move || show.get()>
                    <span class="legend"><i class="added"></i>"new text"<i class="removed"></i>"old text"<i class="other"></i>"anything else that changed"</span>
                </Show>
                <span class="grow"></span>
                <Show when=move || { n > 1 }>
                    <button disabled=move || page.get() == 0 on:click=move |_| page.update(|p| *p -= 1) aria-label="Previous page">{crate::icon("M15 6l-6 6 6 6")}</button>
                    <span>{move || format!("Page {} of {n}", page.get() + 1)}</span>
                    <button disabled=move || { page.get() + 1 >= n } on:click=move |_| page.update(|p| *p += 1) aria-label="Next page">{crate::icon("M9 6l6 6-6 6")}</button>
                </Show>
            </div>
            <div class="sides">
                {move || {
                    let p = page.get();
                    let info = pages.with_value(|v| v.get(p as usize).cloned()).unwrap_or(PageInfo { width: 612.0, height: 792.0 });
                    view! {
                        <figure>
                            <figcaption>"Before"</figcaption>
                            <div class="sheet" style=format!("aspect-ratio:{}/{}", info.width, info.height)>
                                <PageCanvas doc=before page=p pts=info.width />
                                <div class="overlay">{overlay("before")}</div>
                            </div>
                        </figure>
                        <figure>
                            <figcaption>"After"</figcaption>
                            <div class="sheet" style=format!("aspect-ratio:{}/{}", info.width, info.height)>
                                <PageCanvas doc=after page=p pts=info.width />
                                <div class="overlay">{overlay("after")}</div>
                            </div>
                        </figure>
                    }
                }}
            </div>
        </div>
    }
}

#[component]
pub(crate) fn PageCanvas(doc: u32, page: u32, pts: f32) -> impl IntoView {
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        let Some(c) = canvas.get() else { return };
        when_visible(c.clone().unchecked_into(), move || draw(c, doc, page, pts));
    });
    view! { <canvas node_ref=canvas></canvas> }
}

/// Draw page `page` of `doc` into canvas `c`, sharp at its shown size.
fn draw(c: web_sys::HtmlCanvasElement, doc: u32, page: u32, pts: f32) {
    let dpr = window().device_pixel_ratio() as f32;
    let css_w = c.client_width().max(300) as f32;
    // as many pixels as the canvas shows, so text stays sharp
    let scale = css_w * dpr / pts.max(1.0);
    spawn_local(async move {
        let engine = Engine::get();
        if let Response::Rendered { width, height, rgba } = engine.ask(Request::Render { doc, page, scale }).await {
            c.set_width(width);
            c.set_height(height);
            let ctx: CanvasRenderingContext2d = c.get_context("2d").ok().flatten().unwrap().unchecked_into();
            if let Ok(img) = ImageData::new_with_u8_clamped_array_and_sh(Clamped(&rgba), width, height) {
                let _ = ctx.put_image_data(&img, 0.0, 0.0);
            }
        }
    });
}

/// Run `f` once, when `el` first comes near the visible part of the page.
fn when_visible(el: web_sys::Element, f: impl FnOnce() + 'static) {
    use std::cell::Cell;
    use wasm_bindgen::prelude::Closure;
    use web_sys::{IntersectionObserver, IntersectionObserverEntry, IntersectionObserverInit};
    let f = Cell::new(Some(f));
    let cb = Closure::<dyn FnMut(js_sys::Array, IntersectionObserver)>::new(move |entries: js_sys::Array, obs: IntersectionObserver| {
        let seen = entries.iter().any(|e| e.unchecked_into::<IntersectionObserverEntry>().is_intersecting());
        if seen {
            obs.disconnect();
            if let Some(f) = f.take() {
                f();
            }
        }
    });
    let opts = IntersectionObserverInit::new();
    opts.set_root_margin("800px 0px");
    let obs = IntersectionObserver::new_with_options(cb.as_ref().unchecked_ref(), &opts).expect("IntersectionObserver");
    obs.observe(&el);
    cb.forget();
}

/// A drawn icon (24-unit grid, 1.8 stroke), the same family everywhere.
pub(crate) fn icon(d: &'static str) -> impl IntoView {
    view! {
        <svg class="ic" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true" focusable="false">
            <path d=d fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
    }
}

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}
