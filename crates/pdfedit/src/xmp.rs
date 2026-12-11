//! XMP metadata: the rules apply to element text and attribute values (the
//! properties), never to tag or attribute names.
use lopdf::{Document, Object};

use crate::pdf;
use crate::rules::{self, Rule};

/// Text of a property as written (named and numbered character references read).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        rest = &rest[i..];
        let end = rest.find(';').filter(|e| *e <= 10);
        let ch = end.and_then(|e| match &rest[1..e] {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            n => {
                let v = match n.strip_prefix("#x").or_else(|| n.strip_prefix("#X")) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => n.strip_prefix('#').and_then(|d| d.parse().ok()),
                };
                v.and_then(char::from_u32)
            }
        });
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn escape(s: &str, attr: bool) -> String {
    let s = s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    if attr { s.replace('"', "&quot;") } else { s }
}

/// Where the markup starting at `rest` (which begins with '<') ends: comments,
/// CDATA sections and processing instructions end at their own closing mark,
/// which may come after a '>' inside them.
fn markup_end(rest: &str) -> (usize, bool) {
    for (open, close) in [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")] {
        if rest.starts_with(open) {
            let end = rest[open.len()..].find(close).map(|i| open.len() + i + close.len()).unwrap_or(rest.len());
            return (end, true);
        }
    }
    let end = rest.find('>').map(|i| i + 1).unwrap_or(rest.len());
    (end, rest.starts_with("<!") || rest.starts_with("</"))
}

/// Apply `rules` to the properties of `xml`; returns the new XML and the changes.
/// A search that gives up is added to `errors` and leaves that property as it was.
pub fn apply_xml(xml: &str, rules: &[Rule], errors: &mut Vec<String>) -> (String, Vec<(String, String, String)>) {
    let mut out = String::with_capacity(xml.len());
    let mut changes = Vec::new();
    let mut rest = xml;
    let mut tag_name = String::new();
    let mut apply = |old: &str| -> String {
        rules::apply_text(old, rules).unwrap_or_else(|e| {
            errors.push(e);
            old.to_string()
        })
    };
    while !rest.is_empty() {
        if rest.starts_with('<') {
            let (end, verbatim) = markup_end(rest);
            let tag = &rest[..end];
            if verbatim {
                out += tag;
            } else {
                // attribute values
                let name_end = tag[1..].find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/').map(|i| i + 1).unwrap_or(tag.len());
                tag_name = tag[1..name_end].to_string();
                let mut t = tag;
                let mut rebuilt = String::new();
                while let Some(eq) = t.find("=\"") {
                    let attr_start = t[..eq].rfind(|c: char| c.is_ascii_whitespace()).map(|i| i + 1).unwrap_or(0);
                    let attr = t[attr_start..eq].to_string();
                    let vstart = eq + 2;
                    let Some(vlen) = t[vstart..].find('"') else { break };
                    let raw = &t[vstart..vstart + vlen];
                    let old = unescape(raw);
                    let new = apply(&old);
                    rebuilt += &t[..vstart];
                    if new != old && !attr.starts_with("xmlns") && !attr.starts_with("rdf:") && !attr.starts_with("x:") {
                        changes.push((format!("XMP {attr}"), old, new.clone()));
                        rebuilt += &escape(&new, true);
                    } else {
                        rebuilt += raw;
                    }
                    t = &t[vstart + vlen..];
                }
                rebuilt += t;
                out += &rebuilt;
            }
            rest = &rest[end..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let raw = &rest[..end];
            let old = unescape(raw);
            let new = apply(&old);
            if new != old && !raw.trim().is_empty() {
                changes.push((format!("XMP {tag_name}"), old.trim().to_string(), new.trim().to_string()));
                out += &escape(&new, false);
            } else {
                out += raw;
            }
            rest = &rest[end..];
        }
    }
    (out, changes)
}

pub fn replace(doc: &mut Document, rules: &[Rule], errors: &mut Vec<String>) -> Vec<(String, String, String)> {
    let Some(id) = doc.catalog().ok().and_then(|c| c.get(b"Metadata").ok()).and_then(pdf::ref_id) else {
        return Vec::new();
    };
    let Ok(Object::Stream(s)) = doc.get_object_mut(id) else { return Vec::new() };
    let data = crate::pdf::decoded(s);
    let Ok(xml) = String::from_utf8(data) else { return Vec::new() };
    let (new, changes) = apply_xml(&xml, rules, errors);
    if !changes.is_empty() {
        s.dict.remove(b"Filter");
        s.dict.remove(b"DecodeParms");
        s.set_plain_content(new.into_bytes());
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_only() {
        let r = Rule::new("2024", "2026", false, false, false).unwrap();
        let xml = r#"<?xpacket begin="2024"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:Description pdf:Producer="Gen 2024" xmlns:pdf="http://ns.adobe.com/pdf/1.3/"><dc:title>Report 2024 &amp; more</dc:title></rdf:Description></x:xmpmeta>"#;
        let (out, ch) = apply_xml(xml, &[r], &mut Vec::new());
        assert!(out.contains(r#"pdf:Producer="Gen 2026""#));
        assert!(out.contains("Report 2026 &amp; more"));
        assert!(out.starts_with(r#"<?xpacket begin="2024"?>"#));
        assert_eq!(ch.len(), 2);
    }

    #[test]
    fn comments_and_numbered_characters() {
        let r = Rule::new("2024", "2026", false, false, false).unwrap();
        let xml = "<a><!-- in 2024 > kept --><dc:title>R&#233;sum&#xE9; 2024 &#38; co</dc:title><![CDATA[2024 > x]]></a>";
        let (out, ch) = apply_xml(xml, &[r], &mut Vec::new());
        assert_eq!(out, "<a><!-- in 2024 > kept --><dc:title>R\u{e9}sum\u{e9} 2026 &amp; co</dc:title><![CDATA[2024 > x]]></a>");
        assert_eq!(ch.len(), 1);
    }
}
