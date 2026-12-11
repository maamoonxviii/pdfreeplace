//! Encoding, glyph-name and standard-font width tables.
//!
//! Copied from hayro-font 0.6.0 (`src/generated`, MIT OR Apache-2.0, by Laurenz Stampfl),
//! which derives them from Apache PDFBox and the Adobe Glyph List / AFM files.
//! See LICENSE-hayro-MIT in this folder.
#![allow(dead_code, clippy::all)]
pub(crate) mod glyph_names;
pub(crate) mod mac_expert;
pub(crate) mod mac_roman;
pub(crate) mod metrics;
pub(crate) mod standard;
pub(crate) mod symbol;
pub(crate) mod win_ansi;
pub(crate) mod zapf_dings;

const PDFDOC_HIGH: [u32; 33] = [
    0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, 0x2039, 0x203A, 0x2212, 0x2030, 0x201E,
    0x201C, 0x201D, 0x2018, 0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160, 0x0178, 0x017D,
    0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0xFFFD, 0x20AC,
];
const PDFDOC_LOW: [u32; 8] = [0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC];

/// PDFDocEncoding (ISO 32000-2 Annex D.3).
pub(crate) fn pdfdoc(b: u8) -> char {
    let u = match b {
        0x18..=0x1F => PDFDOC_LOW[(b - 0x18) as usize],
        0x80..=0xA0 => PDFDOC_HIGH[(b - 0x80) as usize],
        _ => b as u32,
    };
    char::from_u32(u).unwrap_or('\u{FFFD}')
}

pub(crate) fn pdfdoc_encode(c: char) -> Option<u8> {
    let u = c as u32;
    if u < 0x18 || (0x20..0x7F).contains(&u) || (0xA1..=0xFF).contains(&u) {
        return Some(u as u8);
    }
    (0x18u8..=0xA0).find(|&b| !(0x7F..0x80).contains(&b) && pdfdoc(b) == c && c != '\u{FFFD}')
}
