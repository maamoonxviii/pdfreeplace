//! pdfreeplace's editing engine (Rust): reads text with its exact positions and
//! fonts, and changes it in place without changing how anything else looks.
pub mod font;
pub mod interp;
pub mod pdf;
pub mod rules;
pub mod locate;
pub mod lines;
pub mod addtext;
pub mod refs;
pub mod relocate;
pub mod edit;
pub mod graphics;
pub mod paragraphs;
pub mod pages;
pub mod security;
pub mod replace;
pub mod xmp;
pub mod fontext;
pub mod extend;
pub mod type3;
pub(crate) mod tables;
pub mod targets;

#[cfg(test)]
mod tests;
