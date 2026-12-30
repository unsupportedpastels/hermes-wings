//! Plain-text parsing and filtering for repository `NEWS.md` release notes.
//!
//! No markup or links are executed; inline formatting is stripped to plain text.
use serde_json::{Value, json};
use std::collections::HashSet;

const HEADING_PREFIX: &str = "## Update ";
const HEADING_SEP: &str = " — ";
const MAX_ITEMS_PER_SECTION: usize = 8;
const MAX_SECTIONS: usize = 64;
const MAX_LINE_CHARS: usize = 280;

/// One dated release-note section from `NEWS.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewsSection {
    pub number: u64,
    pub date: String,
    pub items: Vec<String>,
}

impl NewsSection {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "number": self.number,
            "date": self.date,
            "items": self.items,
        })
    }
}

/// Parses a heading of the exact form `## Update <N> — <YYYY-MM-DD>`.
pub fn parse_heading(line: &str) -> Option<(u64, &str)> {
    let rest = line.trim_end_matches('\r').strip_prefix(HEADING_PREFIX)?;
    let (num_str, date) = rest.split_once(HEADING_SEP)?;
    if num_str.is_empty()
        || num_str.starts_with('0')
        || !num_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let number: u64 = num_str.parse().ok()?;
    if !is_iso_date(date) {
        return None;
    }
    Some((number, date))
}

fn is_iso_date(date: &str) -> bool {
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let month = (b[5] - b'0') * 10 + (b[6] - b'0');
    let day = (b[8] - b'0') * 10 + (b[9] - b'0');
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// Returns the highest valid section number in `text`, or `None`.
pub fn latest_number(text: &str) -> Option<u64> {
    text.lines().filter_map(parse_heading).map(|(n, _)| n).max()
}

/// Returns sections strictly newer than `installed`, newest first, plain text only.
pub fn newer_sections(text: &str, installed: u64) -> Vec<NewsSection> {
    let mut sections: Vec<NewsSection> = Vec::new();
    let mut current: Option<NewsSection> = None;
    let mut seen = HashSet::new();

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some((number, date)) = parse_heading(line) {
            push_if_ready(&mut sections, current.take());
            if sections.len() >= MAX_SECTIONS {
                break;
            }
            if number > installed && seen.insert(number) {
                current = Some(NewsSection {
                    number,
                    date: date.to_owned(),
                    items: Vec::new(),
                });
            }
            continue;
        }
        let Some(section) = current.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("<!--") {
            continue;
        }
        if section.items.len() >= MAX_ITEMS_PER_SECTION {
            continue;
        }
        let body = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        let cleaned = plain_line(body);
        if !cleaned.is_empty() {
            section.items.push(cleaned);
        }
    }
    push_if_ready(&mut sections, current);
    sections.sort_by_key(|a| std::cmp::Reverse(a.number));
    sections
}

fn push_if_ready(out: &mut Vec<NewsSection>, section: Option<NewsSection>) {
    if let Some(s) = section
        && !s.items.is_empty()
        && out.len() < MAX_SECTIONS
    {
        out.push(s);
    }
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}'
        )
}

/// Converts one line to inert plain text (unwraps `[label](url)`, removes inline markers).
pub fn plain_line(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().filter(|&c| !is_unsafe_char(c)).collect();
    let mut out = String::with_capacity(chars.len().min(MAX_LINE_CHARS));
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '['
            && let Some(label_end) = chars[i + 1..].iter().position(|&ch| ch == ']')
        {
            let close_bracket = i + 1 + label_end;
            if chars.get(close_bracket + 1) == Some(&'(')
                && let Some(url_end) = chars[close_bracket + 2..].iter().position(|&ch| ch == ')')
            {
                for &ch in &chars[i + 1..close_bracket] {
                    if ch != '`' && ch != '*' {
                        out.push(ch);
                    }
                }
                i = close_bracket + 2 + url_end + 1;
                continue;
            }
        }
        if c == '`' || c == '*' {
            i += 1;
            continue;
        }
        if c == '_' && chars.get(i + 1) == Some(&'_') {
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    let mut collapsed = String::with_capacity(out.len());
    let mut prev_space = true;
    let mut count = 0;
    for c in out.chars() {
        if count >= MAX_LINE_CHARS {
            break;
        }
        if c.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
                count += 1;
            }
        } else {
            collapsed.push(c);
            prev_space = false;
            count += 1;
        }
    }
    collapsed.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strict_headings_only() {
        assert_eq!(
            parse_heading("## Update 6 — 2026-12-30"),
            Some((6, "2026-12-30"))
        );
        assert_eq!(
            parse_heading("## Update 12 — 2026-01-05\r"),
            Some((12, "2026-01-05"))
        );
        assert_eq!(parse_heading("## Update 0 — 2026-12-30"), None);
        assert_eq!(parse_heading("## Update 01 — 2026-12-30"), None);
        assert_eq!(parse_heading("## Update 1 — 2026-13-01"), None);
        assert_eq!(parse_heading("## Update 1 — 2026-12-00"), None);
        assert_eq!(parse_heading("## Update 1 - 2026-12-30"), None);
        assert_eq!(parse_heading("### Update 1 — 2026-12-30"), None);
    }

    #[test]
    fn filters_dedupes_sorts_and_caps_sections() {
        let mut text = String::from("## Update 1 — 2026-12-28\n- Old.\n\n");
        text.push_str("## Update 3 — 2026-12-30\n");
        for i in 1..=10 {
            text.push_str(&format!("- Line {i}.\n"));
        }
        text.push_str("\n## Update 2 — 2026-12-29\n- Middle.\n");
        text.push_str("\n## Update 3 — 2026-12-31\n- Duplicate ignored.\n");
        text.push_str("\n## Update 4 — 2026-12-31\n\n");

        assert_eq!(latest_number(&text), Some(4));
        let got = newer_sections(&text, 1);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].number, 3);
        assert_eq!(got[0].items.len(), MAX_ITEMS_PER_SECTION);
        assert_eq!(got[0].items[7], "Line 8.");
        assert_eq!(got[1].number, 2);
        assert_eq!(got[1].items, vec!["Middle."]);
    }
}
