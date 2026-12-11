//! Opening and saving documents, and small helpers over lopdf objects.
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    NeedsPassword,
    WrongPassword,
    NotAPdf(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsPassword => write!(f, "this PDF needs its password"),
            Self::WrongPassword => write!(f, "that password doesn't open this PDF"),
            Self::NotAPdf(e) => write!(f, "this file isn't a readable PDF ({e})"),
        }
    }
}

/// Open `bytes`, decrypting with `password` when the file is locked.
/// The document remembers its encryption and is saved locked the same way.
pub fn open(bytes: &[u8], password: Option<&str>) -> Result<Document, OpenError> {
    // lopdf only finds an encryption dictionary that is its own object; MuPDF (and
    // tools built on it) write it straight into the trailer
    let hoisted = hoist_inline_encrypt(bytes);
    let bytes = hoisted.as_deref().unwrap_or(bytes);
    let opts = match password {
        Some(p) => LoadOptions::with_password(p),
        None => LoadOptions::default(),
    };
    match Document::load_mem_with_options(bytes, opts) {
        // still locked: lopdf opens it without decrypting when the password doesn't fit
        Ok(d) if d.trailer.has(b"Encrypt") && d.encryption_state.is_none() => {
            if password.is_some_and(|p| !p.is_empty()) {
                return Err(OpenError::WrongPassword);
            }
            // locked only against printing/copying: the open password is empty
            match Document::load_mem_with_options(bytes, LoadOptions::with_password("")) {
                Ok(d) if !(d.trailer.has(b"Encrypt") && d.encryption_state.is_none()) => Ok(d),
                _ => Err(OpenError::NeedsPassword),
            }
        }
        Ok(d) => Ok(d),
        Err(lopdf::Error::InvalidPassword) | Err(lopdf::Error::Decryption(_)) => {
            if password.is_some_and(|p| !p.is_empty()) {
                Err(OpenError::WrongPassword)
            } else {
                // an empty user password opens many "locked" files
                if password.is_none() {
                    if let Ok(d) = Document::load_mem_with_options(bytes, LoadOptions::with_password("")) {
                        if !(d.trailer.has(b"Encrypt") && d.encryption_state.is_none()) {
                            return Ok(d);
                        }
                    }
                }
                Err(OpenError::NeedsPassword)
            }
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.to_lowercase().contains("password") {
                Err(if password.is_some_and(|p| !p.is_empty()) { OpenError::WrongPassword } else { OpenError::NeedsPassword })
            } else {
                Err(OpenError::NotAPdf(msg))
            }
        }
    }
}

/// When the last trailer holds its /Encrypt dictionary inline, the same file with
/// one appended update that moves it into an object of its own (the trailer then
/// refers to it). Nothing else changes: the keys don't depend on where it is kept.
pub(crate) fn hoist_inline_encrypt(bytes: &[u8]) -> Option<Vec<u8>> {
    // the key itself, not /EncryptMetadata inside the dictionary
    let at = bytes.windows(9).rposition(|w| &w[..8] == b"/Encrypt" && !w[8].is_ascii_alphanumeric())?;
    let mut i = at + 8;
    while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    if bytes.get(i..i + 2)? != b"<<" {
        return None;
    }
    let dict = balanced_dict(bytes, i)?;
    let prev = bytes.windows(9).rposition(|w| w == b"startxref").and_then(|p| {
        let rest = std::str::from_utf8(&bytes[p + 9..]).ok()?;
        rest.split_whitespace().next()?.parse::<usize>().ok()
    })?;
    let doc = Document::load_mem(bytes).ok()?;
    let size = doc.trailer.get(b"Size").and_then(Object::as_i64).ok()?.max(doc.max_id as i64 + 1);
    let mut t = format!("/Size {} /Prev {prev} /Encrypt {size} 0 R", size + 1);
    for key in [&b"Root"[..], b"Info"] {
        if let Ok((n, g)) = doc.trailer.get(key).and_then(Object::as_reference) {
            t += &format!(" /{} {n} {g} R", String::from_utf8_lossy(key));
        }
    }
    if let Ok(ids) = doc.trailer.get(b"ID").and_then(Object::as_array) {
        t += " /ID [";
        for id in ids {
            if let Ok(s) = id.as_str() {
                t += "<";
                t += &s.iter().map(|b| format!("{b:02X}")).collect::<String>();
                t += ">";
            }
        }
        t += "]";
    }
    let mut out = bytes.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let obj_at = out.len();
    out.extend_from_slice(format!("{size} 0 obj\n").as_bytes());
    out.extend_from_slice(dict);
    out.extend_from_slice(b"\nendobj\n");
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n{size} 1\n{obj_at:010} 00000 n \ntrailer\n<<{t}>>\nstartxref\n{xref_at}\n%%EOF\n").as_bytes());
    Some(out)
}

/// The `<< … >>` starting at `start`, skipping strings so their brackets don't count.
fn balanced_dict(b: &[u8], start: usize) -> Option<&[u8]> {
    let (mut i, mut depth) = (start, 0usize);
    while i < b.len() {
        match b[i] {
            b'<' if b.get(i + 1) == Some(&b'<') => {
                depth += 1;
                i += 2;
            }
            b'>' if b.get(i + 1) == Some(&b'>') => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(&b[start..i]);
                }
            }
            b'<' => i += b[i..].iter().position(|&c| c == b'>')? + 1,
            b'(' => {
                let mut nest = 0usize;
                loop {
                    match *b.get(i)? {
                        b'\\' => i += 1,
                        b'(' => nest += 1,
                        b')' => {
                            nest -= 1;
                            if nest == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Save; a document that was opened locked is saved locked the same way
/// (same passwords, permissions and method). The document is spent afterwards.
pub fn save(doc: &mut Document) -> Result<Vec<u8>, String> {
    // nothing unused is written: content an edit replaced or removed (a page's
    // old drawing instructions, a deleted image) must not stay in the file
    doc.prune_objects();
    if let Some(state) = doc.encryption_state.take() {
        doc.encrypt(&state).map_err(|e| format!("the file couldn't be locked again ({e})"))?;
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Follow references.
pub fn resolve<'a>(doc: &'a Document, obj: &'a Object) -> &'a Object {
    doc.dereference(obj).map(|(_, o)| o).unwrap_or(obj)
}

pub fn dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve(doc, obj) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

pub fn get<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    d.get(key).ok().map(|o| resolve(doc, o))
}

pub fn get_dict<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    d.get(key).ok().and_then(|o| dict(doc, o))
}

pub fn get_name<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    match get(doc, d, key)? {
        Object::Name(n) => Some(n),
        _ => None,
    }
}

pub fn num(o: &Object) -> Option<f64> {
    match o {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r as f64),
        _ => None,
    }
}

pub fn get_num(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<f64> {
    get(doc, d, key).and_then(num)
}

pub fn get_array<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Vec<Object>> {
    match get(doc, d, key)? {
        Object::Array(a) => Some(a),
        _ => None,
    }
}

pub fn nums(doc: &Document, arr: &[Object]) -> Vec<f64> {
    arr.iter().filter_map(|o| num(resolve(doc, o))).collect()
}

/// Decoded data of the stream `obj` refers to.
pub fn stream_data(doc: &Document, obj: &Object) -> Option<Vec<u8>> {
    match resolve(doc, obj) {
        Object::Stream(s) => Some(decoded(s)),
        _ => None,
    }
}

/// The most one stream may decode to. A few bytes can be written to unpack
/// into gigabytes; nothing a page or font really holds comes near this.
pub const MAX_DECODED: usize = 256 << 20;

/// A stream's decoded data: as stored when it has no (readable) filter, empty
/// when it would unpack past `MAX_DECODED`.
pub fn decoded(s: &lopdf::Stream) -> Vec<u8> {
    match s.decompressed_content_with_limit(MAX_DECODED) {
        Ok(d) => d,
        Err(e) if e.to_string().contains("limit") => Vec::new(),
        Err(_) => s.content.clone(),
    }
}

/// A page's drawing instructions (all its content streams), bounded like `decoded`.
pub fn page_content(doc: &Document, page: ObjectId) -> Vec<u8> {
    doc.get_page_content_with_limit(page, MAX_DECODED).unwrap_or_default()
}

pub fn ref_id(obj: &Object) -> Option<ObjectId> {
    match obj {
        Object::Reference(r) => Some(*r),
        _ => None,
    }
}

/// A PDF text string (UTF-16BE with BOM, or PDFDocEncoding) as Rust text.
pub fn text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..].chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() >= 3 && bytes[..3] == [0xEF, 0xBB, 0xBF] {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        bytes.iter().map(|&b| crate::tables::pdfdoc(b)).collect()
    }
}

/// Rust text as a PDF text string: PDFDocEncoding when it fits, else UTF-16BE.
pub fn to_text_string(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        match crate::tables::pdfdoc_encode(ch) {
            Some(b) => out.push(b),
            None => {
                let mut v = vec![0xFE, 0xFF];
                for u in s.encode_utf16() {
                    v.extend_from_slice(&u.to_be_bytes());
                }
                return v;
            }
        }
    }
    out
}
