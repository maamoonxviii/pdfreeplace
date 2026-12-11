//! The few browser features easiest reached from JavaScript: the on-device font
//! store (IndexedDB), installed fonts (Local Font Access, Chromium) and downloads.
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = r#"
const DB = 'pdfreeplace', STORE = 'fonts';
function db() {
  return new Promise((ok, err) => {
    const r = indexedDB.open(DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore(STORE, { autoIncrement: true });
    r.onsuccess = () => ok(r.result);
    r.onerror = () => err(r.error);
  });
}
export async function storedFonts() {
  try {
    const d = await db();
    return await new Promise((ok, err) => {
      const out = [];
      const c = d.transaction(STORE).objectStore(STORE).openCursor();
      c.onsuccess = () => { const cur = c.result; if (cur) { out.push(new Uint8Array(cur.value)); cur.continue(); } else ok(out); };
      c.onerror = () => err(c.error);
    });
  } catch (e) { return []; }
}
export async function storeFont(bytes) {
  const d = await db();
  await new Promise((ok, err) => {
    const t = d.transaction(STORE, 'readwrite');
    t.objectStore(STORE).add(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));
    t.oncomplete = ok; t.onerror = () => err(t.error);
  });
}
export async function forgetFonts() {
  const d = await db();
  await new Promise((ok) => { const t = d.transaction(STORE, 'readwrite'); t.objectStore(STORE).clear(); t.oncomplete = ok; });
}
export function canUseInstalledFonts() { return 'queryLocalFonts' in window; }
const norm = (s) => s.replace(/[ \-_,]/g, '').toLowerCase().replace(/(.)regular$/, '$1');
export async function installedFonts(names) {
  const want = new Set(names.map(norm));
  const out = [];
  for (const f of await window.queryLocalFonts()) {
    if (want.has(norm(f.postscriptName)) || want.has(norm(f.fullName))) {
      out.push(new Uint8Array(await (await f.blob()).arrayBuffer()));
    }
  }
  return out;
}
// a picture file → pixels (at most 2400 px on its longest side); JPEG bytes kept when untouched
export async function decodeImage(file) {
  const bmp = await createImageBitmap(file);
  const scale = Math.min(1, 2400 / Math.max(bmp.width, bmp.height));
  const w = Math.max(1, Math.round(bmp.width * scale)), h = Math.max(1, Math.round(bmp.height * scale));
  const c = new OffscreenCanvas(w, h);
  const ctx = c.getContext('2d');
  ctx.drawImage(bmp, 0, 0, w, h);
  const rgba = new Uint8Array(ctx.getImageData(0, 0, w, h).data.buffer);
  let jpeg = null;
  if (scale === 1 && (file.type === 'image/jpeg' || /\.jpe?g$/i.test(file.name))) jpeg = new Uint8Array(await file.arrayBuffer());
  return [w, h, rgba, jpeg];
}
// a .zip of several files (stored, not compressed: PDFs are compressed already)
const CRC = new Uint32Array(256).map((_, n) => { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xEDB88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
function crc32(b) { let c = 0xFFFFFFFF; for (let i = 0; i < b.length; i++) c = CRC[(c ^ b[i]) & 255] ^ (c >>> 8); return (c ^ 0xFFFFFFFF) >>> 0; }
export function downloadZip(name, names, files) {
  const enc = new TextEncoder(), parts = [], central = [];
  let offset = 0;
  const u16 = (v) => [v & 255, (v >> 8) & 255], u32 = (v) => [v & 255, (v >> 8) & 255, (v >> 16) & 255, (v >>> 24) & 255];
  names.forEach((n, i) => {
    const data = files[i], fname = enc.encode(n), crc = crc32(data);
    const head = new Uint8Array([0x50,0x4b,3,4, ...u16(20), ...u16(0x0800), ...u16(0), ...u16(0), ...u16(0x21), ...u32(crc), ...u32(data.length), ...u32(data.length), ...u16(fname.length), ...u16(0)]);
    parts.push(head, fname, data);
    central.push(new Uint8Array([0x50,0x4b,1,2, ...u16(20), ...u16(20), ...u16(0x0800), ...u16(0), ...u16(0), ...u16(0x21), ...u32(crc), ...u32(data.length), ...u32(data.length), ...u16(fname.length), ...u16(0), ...u16(0), ...u16(0), ...u16(0), ...u32(0), ...u32(offset)]), fname);
    offset += head.length + fname.length + data.length;
  });
  const size = central.reduce((s, p) => s + p.length, 0);
  const end = new Uint8Array([0x50,0x4b,5,6, 0,0, 0,0, ...u16(names.length), ...u16(names.length), ...u32(size), ...u32(offset), 0,0]);
  const url = URL.createObjectURL(new Blob([...parts, ...central, end], { type: 'application/zip' }));
  const a = document.createElement('a'); a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 30000);
}
export function download(name, bytes) {
  const url = URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' }));
  const a = document.createElement('a');
  a.href = url; a.download = name; document.body.appendChild(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 30000);
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name = storedFonts)]
    async fn stored_fonts_js() -> JsValue;
    #[wasm_bindgen(js_name = storeFont, catch)]
    async fn store_font_js(bytes: &[u8]) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = forgetFonts)]
    async fn forget_fonts_js() -> JsValue;
    #[wasm_bindgen(js_name = canUseInstalledFonts)]
    pub fn can_use_installed_fonts() -> bool;
    #[wasm_bindgen(js_name = installedFonts, catch)]
    async fn installed_fonts_js(names: Vec<String>) -> Result<JsValue, JsValue>;
    pub fn download(name: &str, bytes: &[u8]);
    #[wasm_bindgen(js_name = downloadZip)]
    pub fn download_zip(name: &str, names: Vec<String>, files: Vec<js_sys::Uint8Array>);
    #[wasm_bindgen(js_name = decodeImage, catch)]
    async fn decode_image_js(file: web_sys::File) -> Result<JsValue, JsValue>;
}

pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub jpeg: Option<Vec<u8>>,
}

/// Read a picture file into pixels, in the browser.
pub async fn decode_image(file: web_sys::File) -> Result<Decoded, String> {
    let v = decode_image_js(file).await.map_err(|_| "this file is not a picture this browser can read".to_string())?;
    let a = js_sys::Array::from(&v);
    let jpeg = a.get(3);
    Ok(Decoded {
        width: a.get(0).as_f64().unwrap_or(0.0) as u32,
        height: a.get(1).as_f64().unwrap_or(0.0) as u32,
        rgba: js_sys::Uint8Array::new(&a.get(2)).to_vec(),
        jpeg: (!jpeg.is_null()).then(|| js_sys::Uint8Array::new(&jpeg).to_vec()),
    })
}

fn arrays(v: JsValue) -> Vec<Vec<u8>> {
    js_sys::Array::from(&v).iter().map(|a| js_sys::Uint8Array::new(&a).to_vec()).collect()
}

pub async fn stored_fonts() -> Vec<Vec<u8>> {
    arrays(stored_fonts_js().await)
}

pub async fn store_font(bytes: &[u8]) -> bool {
    store_font_js(bytes).await.is_ok()
}

pub async fn forget_fonts() {
    forget_fonts_js().await;
}

/// Font files installed on this computer with these names (asks permission once).
pub async fn installed_fonts(names: Vec<String>) -> Result<Vec<Vec<u8>>, String> {
    installed_fonts_js(names).await.map(arrays).map_err(|e| e.as_string().unwrap_or_else(|| "the browser said no".into()))
}
