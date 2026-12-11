//! Messages between the interface (main thread) and the engine (Web Worker).
//! Each message is one postcard-encoded byte buffer, transferred, not copied.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub id: u32,
    pub body: T,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// Open a PDF (its bytes). `password` only when the user typed one.
    Open { name: String, bytes: Vec<u8>, password: Option<String> },
    /// Draw one page at `scale` pixels per PDF point.
    Render { doc: u32, page: u32, scale: f32 },
    Close { doc: u32 },
    /// Replace text in `doc`; the result becomes a new document.
    Replace { doc: u32, rules: Vec<RuleSpec>, fit: Fit, align: Align, metadata: bool, strict: bool },
    /// Changed areas of `page` between two open documents.
    Changes { before: u32, after: u32, page: u32 },
    /// The file's bytes (for downloading).
    Bytes { doc: u32 },
    /// Add font files to the engine's library for this session (from the device).
    AddFonts { fonts: Vec<Vec<u8>> },
    /// What the engine's library holds.
    ListFonts,
    /// The editable lines of a page.
    Lines { doc: u32, page: u32 },
    /// The document's own fonts (for new text).
    DocFonts { doc: u32 },
    /// One editor save; the result becomes a new document.
    Save { doc: u32, edits: Vec<LineEditSpec>, moves: Vec<MoveSpec>, added: Vec<NewTextSpec>, images: Vec<ImageOpSpec>, items: Vec<ItemSpec> },
    /// The images drawn on a page.
    Images { doc: u32, page: u32 },
    /// The paragraphs of a page.
    Paragraphs { doc: u32, page: u32 },
    /// Retype one paragraph (saved on its own); the result becomes a new document.
    SaveParagraph { doc: u32, para_id: String, old: String, new: String },
    /// Rebuild the page list; `sources` maps plan keys to open documents ("doc" is `doc`).
    Pages { doc: u32, plan: Vec<PlanEntry>, sources: Vec<(String, u32)> },
    /// A new PDF with only these pages of `doc` (checked), for downloading.
    Extract { doc: u32, pages: Vec<u32> },
    /// What protection a file has.
    Inspect { bytes: Vec<u8>, password: Option<String> },
    /// An unlocked copy (the password the user knows), checked to be the same document.
    Unlock { bytes: Vec<u8>, password: Option<String> },
    /// A copy that needs `new_password`, with the chosen limits, checked to be the same document.
    Protect { bytes: Vec<u8>, current: Option<String>, new_password: String, allow_print: bool, allow_copy: bool, allow_edit: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum PlanEntry {
    Page { src: String, page: u32, rotate: i64 },
    Blank { width: f64, height: f64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SecurityInfo {
    pub encrypted: bool,
    pub needs_password: bool,
    pub restrictions: Vec<String>,
    pub method: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ParaInfo {
    pub id: String,
    pub text: String,
    pub rect: [f64; 4],
    pub lines: u32,
    pub align: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageInfo {
    pub id: String,
    pub rect: [f64; 4],
    pub draws: u32,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageOpSpec {
    pub id: String,
    /// None: delete
    pub to: Option<[f64; 4]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ItemKind {
    Image { width: u32, height: u32, rgba: Vec<u8>, jpeg: Option<Vec<u8>> },
    Ink,
    Line,
    Rect,
    Ellipse,
    Highlight,
    Whiteout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemSpec {
    pub kind: ItemKind,
    pub page: u32,
    pub rect: Option<[f64; 4]>,
    pub points: Vec<Vec<[f64; 2]>>,
    pub color: [f64; 3],
    pub width: f64,
    pub fill: Option<[f64; 3]>,
    pub opacity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LineInfo {
    pub id: String,
    pub text: String,
    /// view-space box on this page, points
    pub rect: [f64; 4],
    pub font: String,
    pub font_key: String,
    pub size: f64,
    pub color: [f64; 3],
    pub origin: [f64; 2],
    pub dir: [f64; 2],
    /// how many pages draw it (a shared element)
    pub pages: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DocFontInfo {
    pub key: String,
    pub name: String,
    pub usable: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LineEditSpec {
    pub line_id: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MoveSpec {
    pub line_id: String,
    pub old: String,
    pub page: u32,
    pub x: f64,
    pub y: f64,
    pub size: Option<f64>,
    pub color: Option<[f64; 3]>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NewTextSpec {
    pub page: u32,
    pub font_key: String,
    pub size: f64,
    pub color: [f64; 3],
    pub x: f64,
    pub y: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveReport {
    pub ok: bool,
    /// notes worth knowing (white-out leaves the text in the file, …)
    pub warnings: Vec<String>,
    /// the new version (when ok)
    pub out: Option<u32>,
    pub pages: Vec<PageInfo>,
    pub errors: Vec<String>,
    pub checks: Vec<CheckInfo>,
    pub missing_fonts: Vec<String>,
    /// the editor's view is out of date: reload the page's lines
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleSpec {
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub whole_word: bool,
    pub ignore_case: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Fit {
    Flow,
    Keep,
    Squeeze,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditInfo {
    pub where_: String,
    pub page: u32,
    pub old: String,
    pub new: String,
    pub ok: bool,
    pub font_action: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckInfo {
    pub name: String,
    pub ok: bool,
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Status {
    /// every change made and every check passed
    Ok,
    /// nothing matched: no new file
    NoMatch,
    /// something failed: no new file is offered
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceReport {
    pub status: Status,
    /// the new document (present when status is Ok)
    pub out: Option<u32>,
    /// a result that failed a check, kept only to be looked at
    pub unverified: Option<u32>,
    pub pages: Vec<PageInfo>,
    pub edits: Vec<EditInfo>,
    /// (where, old, new): title, properties, form fields, comments
    pub metadata: Vec<(String, String, String)>,
    pub checks: Vec<CheckInfo>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// fonts the change needed but this device doesn't have
    pub missing_fonts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ChangeBoxes {
    pub added: Vec<[f64; 4]>,
    pub removed: Vec<[f64; 4]>,
    pub other: Vec<[f64; 4]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontInfo {
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PageInfo {
    /// Size as shown (rotation applied), in PDF points.
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Opened { doc: u32, name: String, pages: Vec<PageInfo> },
    NeedsPassword { wrong: bool },
    /// Straight RGBA, `width * height * 4` bytes, on white.
    Rendered { width: u32, height: u32, rgba: Vec<u8> },
    Done,
    Error(String),
    Replaced(Box<ReplaceReport>),
    Changes(ChangeBoxes),
    Bytes(Vec<u8>),
    Fonts(Vec<FontInfo>),
    Lines(Vec<LineInfo>),
    DocFonts(Vec<DocFontInfo>),
    Saved(Box<SaveReport>),
    Images(Vec<ImageInfo>),
    Paragraphs(Vec<ParaInfo>),
    Security(SecurityInfo),
}

pub fn encode<T: Serialize>(id: u32, body: &T) -> Vec<u8> {
    postcard::to_allocvec(&Envelope { id, body }).expect("messages always encode")
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<Envelope<T>, String> {
    postcard::from_bytes(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let b = encode(7, &Request::Render { doc: 1, page: 2, scale: 1.5 });
        let e: Envelope<Request> = decode(&b).unwrap();
        assert_eq!(e.id, 7);
        assert!(matches!(e.body, Request::Render { doc: 1, page: 2, .. }));
    }
}
