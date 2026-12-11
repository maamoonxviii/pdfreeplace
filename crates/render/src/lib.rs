//! Drawing pages with hayro, an interpreter independent of the engine's own.
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// Largest side of a drawn page, in pixels (keeps memory bounded).
pub const MAX_SIDE: f32 = 8000.0;

#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    NeedsPassword,
    WrongPassword,
    /// Encrypted in a way that can't be read here.
    Unsupported,
    NotAPdf,
}

pub struct Document {
    pdf: Pdf,
}

pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA on white.
    pub rgba: Vec<u8>,
}

impl Document {
    pub fn open(bytes: Vec<u8>, password: Option<&str>) -> Result<Self, OpenError> {
        match Pdf::new_with_password(bytes, password.unwrap_or("")) {
            Ok(pdf) => Ok(Self { pdf }),
            Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) if password.is_some_and(|p| !p.is_empty()) => {
                Err(OpenError::WrongPassword)
            }
            Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => Err(OpenError::NeedsPassword),
            Err(LoadPdfError::Decryption(_)) => Err(OpenError::Unsupported),
            Err(_) => Err(OpenError::NotAPdf),
        }
    }

    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Shown size of each page in points (rotation applied).
    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        self.pdf.pages().iter().map(|p| p.render_dimensions()).collect()
    }

    /// Draw page `index` at `scale` pixels per point (clamped to `MAX_SIDE`).
    pub fn render(&self, index: usize, scale: f32) -> Option<Bitmap> {
        let page = self.pdf.pages().get(index)?;
        let (w, h) = page.render_dimensions();
        let scale = scale.min(MAX_SIDE / w.max(h).max(1.0)).max(0.01);
        let cache = RenderCache::new();
        let pix = hayro::render(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
        );
        // on an opaque white background premultiplied and straight alpha agree
        Some(Bitmap { width: pix.width() as u32, height: pix.height() as u32, rgba: pix.data_as_u8_slice().to_vec() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/report.pdf"))
            .expect("tests/fixtures/report.pdf")
    }

    #[test]
    fn draws_a_page() {
        let doc = Document::open(fixture(), None).unwrap();
        assert!(doc.page_count() >= 1);
        let bm = doc.render(0, 1.0).unwrap();
        assert_eq!(bm.rgba.len(), (bm.width * bm.height * 4) as usize);
        // something other than white was drawn
        assert!(bm.rgba.chunks(4).any(|p| p[0] < 200));
    }

    #[test]
    fn not_a_pdf() {
        assert_eq!(Document::open(b"hello".to_vec(), None).err(), Some(OpenError::NotAPdf));
    }
}
