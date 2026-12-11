//! Replacement rules: literal or pattern, whole words, ignoring capitals.
//! Patterns use Python-style syntax, including its
//! replacement syntax (`\1`, `\g<name>`).
use fancy_regex::{Captures, Regex, RegexBuilder};

/// End of the message when a pattern search gives up.
pub const TOO_SLOW: &str = "takes too long to search with on this text; make it simpler (a repeat inside a repeat, like (a+)+, is the usual cause)";

#[derive(Debug, Clone)]
pub struct Rule {
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub whole_word: bool,
    pub ignore_case: bool,
    pattern: Regex,
}

/// Python's `re` syntax differs from fancy-regex in a few spellings.
fn python_to_rust(p: &str) -> String {
    // (?P=name) back-reference → \k<name>
    let mut out = String::new();
    let mut rest = p;
    while let Some(i) = rest.find("(?P=") {
        out += &rest[..i];
        let after = &rest[i + 4..];
        match after.find(')') {
            Some(j) => {
                out += &format!("\\k<{}>", &after[..j]);
                rest = &after[j + 1..];
            }
            None => {
                out += &rest[i..];
                rest = "";
            }
        }
    }
    out + rest
}

impl Rule {
    pub fn new(find: &str, replace: &str, regex: bool, whole_word: bool, ignore_case: bool) -> Result<Rule, String> {
        if find.is_empty() {
            return Err("rule 'find' must not be empty".into());
        }
        let mut body = if regex { python_to_rust(find) } else { fancy_regex::escape(find).into_owned() };
        if whole_word {
            body = format!(r"(?<!\w)(?:{body})(?!\w)");
        }
        let pattern = RegexBuilder::new(&body)
            .case_insensitive(ignore_case)
            .build()
            .map_err(|e| format!("invalid regex {find:?}: {e}"))?;
        let r = Rule { find: find.into(), replace: replace.into(), regex, whole_word, ignore_case, pattern };
        if regex {
            r.check_template()?;
        }
        Ok(r)
    }

    fn groups(&self) -> (usize, Vec<String>) {
        let names = self.pattern.capture_names().flatten().map(String::from).collect();
        (self.pattern.captures_len(), names)
    }

    fn check_template(&self) -> Result<(), String> {
        let (n, names) = self.groups();
        for part in parse_template(&self.replace).map_err(|e| format!("invalid replacement {:?}: {e}", self.replace))? {
            match part {
                Part::Group(g) if g >= n => return Err(format!("invalid replacement {:?}: invalid group reference {g}", self.replace)),
                Part::Named(ref s) if !names.contains(s) => {
                    return Err(format!("invalid replacement {:?}: unknown group name '{s}'", self.replace));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn pattern(&self) -> &Regex {
        &self.pattern
    }

    pub fn expand(&self, m: &Captures<'_, str>) -> String {
        if !self.regex {
            return self.replace.clone();
        }
        let mut out = String::new();
        for part in parse_template(&self.replace).unwrap_or_default() {
            match part {
                Part::Lit(s) => out += &s,
                Part::Group(g) => out += m.get(g).map(|x| x.as_str()).unwrap_or(""),
                Part::Named(n) => out += m.name(&n).map(|x| x.as_str()).unwrap_or(""),
            }
        }
        out
    }

    /// All matches in `hay`: (byte start, byte end, replacement). An error when
    /// the search gave up part-way (a pattern that takes too long): a partial
    /// list would leave later matches unchanged without anyone noticing.
    pub fn find_all(&self, hay: &str) -> Result<Vec<(usize, usize, String)>, String> {
        let mut out = Vec::new();
        for c in self.pattern.captures_iter(hay) {
            let c = c.map_err(|_| format!("the pattern {:?} {TOO_SLOW}", self.find))?;
            let Some(m) = c.get(0) else { continue };
            if m.end() > m.start() {
                out.push((m.start(), m.end(), self.expand(&c)));
            }
        }
        Ok(out)
    }

    pub fn describe(&self) -> String {
        let flags: Vec<&str> = [("regex", self.regex), ("whole-word", self.whole_word), ("ignore-case", self.ignore_case)]
            .iter()
            .filter(|f| f.1)
            .map(|f| f.0)
            .collect();
        let mut s = format!("{:?} -> {:?}", self.find, self.replace);
        if !flags.is_empty() {
            s += &format!(" [{}]", flags.join(", "));
        }
        s
    }
}

#[derive(Debug)]
enum Part {
    Lit(String),
    Group(usize),
    Named(String),
}

/// Python `re` replacement template.
fn parse_template(t: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let cs: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] != '\\' {
            lit.push(cs[i]);
            i += 1;
            continue;
        }
        let Some(&n) = cs.get(i + 1) else { return Err("bad escape (end of pattern)".into()) };
        let flush = |parts: &mut Vec<Part>, lit: &mut String| {
            if !lit.is_empty() {
                parts.push(Part::Lit(std::mem::take(lit)));
            }
        };
        match n {
            '0'..='9' => {
                let mut j = i + 1;
                let mut v = String::new();
                while j < cs.len() && cs[j].is_ascii_digit() && v.len() < 2 {
                    v.push(cs[j]);
                    j += 1;
                }
                flush(&mut parts, &mut lit);
                parts.push(Part::Group(v.parse().unwrap()));
                i = j;
            }
            'g' => {
                if cs.get(i + 2) != Some(&'<') {
                    return Err("missing <".into());
                }
                let close = cs[i + 3..].iter().position(|&c| c == '>').ok_or("missing >")?;
                let name: String = cs[i + 3..i + 3 + close].iter().collect();
                flush(&mut parts, &mut lit);
                match name.parse::<usize>() {
                    Ok(g) => parts.push(Part::Group(g)),
                    Err(_) => parts.push(Part::Named(name)),
                }
                i += 4 + close;
            }
            'n' => {
                lit.push('\n');
                i += 2;
            }
            't' => {
                lit.push('\t');
                i += 2;
            }
            'r' => {
                lit.push('\r');
                i += 2;
            }
            '\\' => {
                lit.push('\\');
                i += 2;
            }
            c if c.is_ascii_alphabetic() => return Err(format!("bad escape \\{c}")),
            c => {
                lit.push('\\');
                lit.push(c);
                i += 2;
            }
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Lit(lit));
    }
    Ok(parts)
}

/// Apply all rules at once, without overlaps (leftmost first, earlier rule wins
/// ties) — the same semantics as the page pass. Used for metadata and fields.
pub fn apply_text(text: &str, rules: &[Rule]) -> Result<String, String> {
    use unicode_normalization::UnicodeNormalization;
    let hay: String = text.nfc().collect();
    let mut found: Vec<(usize, usize, usize, String)> = Vec::new();
    for (ri, r) in rules.iter().enumerate() {
        for (s, e, new) in r.find_all(&hay)? {
            found.push((s, e, ri, new));
        }
    }
    found.sort_by_key(|f| (f.0, f.2));
    let mut out = String::new();
    let mut pos = 0;
    for (s, e, _, new) in found {
        if s < pos {
            continue;
        }
        out += &hay[pos..s];
        out += &new;
        pos = e;
    }
    Ok(out + &hay[pos..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_whole_word_case() {
        let r = Rule::new("2024", "2026", false, true, false).unwrap();
        assert_eq!(apply_text("2024 20240 1999-2024 2024's", &[r]).unwrap(), "2026 20240 1999-2026 2026's");
        let r = Rule::new("total", "Sum", false, false, true).unwrap();
        assert_eq!(apply_text("Total TOTAL", &[r]).unwrap(), "Sum Sum");
        let r = Rule::new("a.b", "x", false, false, false).unwrap();
        assert_eq!(apply_text("a.b axb", &[r]).unwrap(), "x axb");
    }

    #[test]
    fn regex_backreferences_python_style() {
        let r = Rule::new(r"(\d\d)/(\d\d)/2024", r"\2.\1.2025", true, false, false).unwrap();
        assert_eq!(apply_text("15/03/2024", &[r]).unwrap(), "03.15.2025");
        let r = Rule::new(r"(?P<y>\d{4})", r"[\g<y>]", true, false, false).unwrap();
        assert_eq!(apply_text("in 2024", &[r]).unwrap(), "in [2024]");
        assert!(Rule::new(r"(\d)", r"\2", true, false, false).is_err());
        assert!(Rule::new("(", "x", true, false, false).is_err());
        assert!(Rule::new("", "x", false, false, false).is_err());
    }

    #[test]
    fn a_search_that_gives_up_is_an_error_not_a_shorter_list() {
        let r = Rule::new("ab|(x+x+)+y", "cd", true, true, false).unwrap();
        let hay = format!("ab {} ab", "x".repeat(40));
        assert!(r.find_all(&hay).is_err());
        assert!(apply_text(&hay, &[r]).is_err());
        // the same pattern on text it handles
        let r = Rule::new("ab|(x+x+)+y", "cd", true, true, false).unwrap();
        assert_eq!(apply_text("ab xxy ab", &[r]).unwrap(), "cd cd cd");
    }

    #[test]
    fn first_rule_wins_and_no_cascade() {
        let a = Rule::new("2024", "2025", false, false, false).unwrap();
        let b = Rule::new("2025", "2026", false, false, false).unwrap();
        assert_eq!(apply_text("2024 2025", &[a, b]).unwrap(), "2025 2026");
    }
}
