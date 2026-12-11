<p align="center">
  <img src="assets/icon.svg" width="72" height="72" alt="">
</p>

<h1 align="center">pdfreeplace</h1>

<p align="center">
  Change text in a PDF and keep everything else exactly as it was.<br>
  Free, open source, and private: your PDFs are opened and changed in your own browser and are never uploaded.
</p>

<p align="center">
  <b><a href="https://maamoonmara.com/pdf/">Try it: maamoonmara.com/pdf</a></b>
</p>

<p align="center">
  <img src="docs/screenshots/replace.png" alt="pdfreeplace showing a corrected PDF before and after, with every change marked">
</p>

## What it does

Fix a date, a name, a price or a typo across one PDF or many. The new text is
written in the document's own font, at the same size, colour and spacing, so it
matches the rest of the page. Every file is then read back and checked against
the original before you can download it.

**Find and replace**
- Many PDFs and many corrections at once (`2024 → 2025` everywhere it appears)
- Whole words only, ignore capitals, or a pattern (regular expression)
- When the new text is longer or shorter: let the rest of the line follow, keep
  everything else in place, or squeeze the text to the old width
- Also corrects the document title and properties, form fields and comments
- *Show changes*: new text, old text and anything else that changed, marked on the page
- Download one file or all of them as a zip

**Editor**
- Retype, delete, move, resize or recolour any line
- Retype a whole paragraph: it is re-wrapped in its own width, every word keeping its style (bold, italic, left, centre, right or justified)
- Add new text in the document's own fonts, or in a font you add
- Pictures, a drawn signature, freehand drawing, lines, rectangles, ellipses, highlight and white-out
- Move, resize or delete pictures already in the PDF
- Every save is checked; versions with undo

**Pages**
- Reorder, turn, delete and add blank pages
- Merge other PDFs in, or download only the pages you tick

**Passwords**
- Open locked PDFs with a password you know, add or change a password, or remove "no printing / no editing" limits
- Passwords are never guessed or cracked

<p align="center">
  <img src="docs/screenshots/editor.png" width="49%" alt="The editor with a line selected">
  <img src="docs/screenshots/pages.png" width="49%" alt="Page tools: turn, reorder, delete, merge">
</p>

## Private by design

pdfreeplace is a static web page. The server that hosts it only hands out its
files: your PDFs, fonts and passwords are opened, changed and checked inside
your browser, in a background worker, and never leave your computer or phone.
Fonts you add are kept in your browser's own storage on your device and can be
removed at any time.

## Checked, not guessed

Each result is read back by an independent checker
([`crates/check`](crates/check)), built on a different PDF reader from the one that
writes it, before you get it:

- the text is exactly the original with your corrections, nothing more
- nothing else on the page changed (pixel comparison outside the edited areas)
- no letters run into each other
- every new letter is drawn, in the original font
- pages, images, links and comments are unchanged

If a check fails, the file is not offered as corrected; you see why, and can
still download the unverified version to inspect it.

**No look-alike fonts.** Many PDFs only carry the letters they use. When a new
letter is missing, pdfreeplace copies it from the *same* font on your device,
and only after checking its shape against the letters already in the PDF. If
the font isn't on your device, it asks you to add the font file instead of
substituting a similar one.

## Run it yourself

Use it at [maamoonmara.com/pdf](https://maamoonmara.com/pdf/), or build and host your own copy. You need [Rust](https://rustup.rs) with the WebAssembly target, and
[Trunk](https://trunkrs.dev):

```sh
rustup target add wasm32-unknown-unknown
cargo install trunk --locked
./build.sh                       # writes the page to dist/
```

Then serve `dist/` with any static web server, for example:

```sh
trunk serve --release            # http://127.0.0.1:8080
```

To host it publicly, see [`deploy/`](deploy): an example nginx site with a
strict Content-Security-Policy generated for each build.

### Command line

The same engine runs on the command line:

```sh
cargo run --release -p cli -- replace in.pdf out.pdf --rule 2024=2025
```

It prints a JSON report of every change and the checker's result. Fonts for
missing letters are looked up in `/usr/share/fonts`, or in the folders listed in
`PDFREEPLACE_FONT_DIRS` (separated by `:`).

### Tests

```sh
cargo test --workspace
```

The tests use the sample PDFs in [`tests/fixtures`](tests/fixtures), made by three
different producers (ReportLab, Ghostscript and headless Chrome). A few tests
need the Liberation and DejaVu fonts installed (`fonts-liberation` and
`fonts-dejavu-core` on Debian and Ubuntu).

## How it is built

| Crate | What it does |
|---|---|
| [`pdfedit`](crates/pdfedit) | The engine: reads text with its exact positions, rewrites the page's own drawing instructions, adds missing letters to fonts, edits lines, paragraphs, graphics and pages ([lopdf](https://github.com/J-F-Liu/lopdf), [fontations](https://github.com/googlefonts/fontations)) |
| [`check`](crates/check) | The independent checker ([hayro](https://github.com/LaurenzV/hayro)) |
| [`render`](crates/render) | Draws pages for the screen |
| [`worker`](crates/worker) | Runs the engine in a Web Worker, so the page stays responsive |
| [`ui`](crates/ui) | The interface ([Leptos](https://leptos.dev)) |
| [`protocol`](crates/protocol) | Messages between the interface and the worker |
| [`cli`](crates/cli) | The command line |

Everything ships as WebAssembly: about 2.7 MB compressed.

## Limits

- Scanned PDFs (pictures of text) have no text to change.
- White-out covers what is under it but does not remove it from the file. To
  really remove text, delete the line or replace it.
- Some text needs the original font file: if a PDF only carries some of the
  letters and the font isn't on your device, you'll be asked to add it.

## Licence

pdfreeplace is dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. The libraries and bundled font
data it uses are listed with their licences in [`licenses.txt`](licenses.txt)
(regenerate it with `python3 scripts/notices.py` after changing dependencies).

The page typefaces are Satoshi and Switzer by the Indian Type Foundry
([Fontshare](https://www.fontshare.com), ITF Free Font License) and JetBrains
Mono (SIL Open Font License 1.1).

---

Made by [maamoon mara](https://maamoonmara.com).
