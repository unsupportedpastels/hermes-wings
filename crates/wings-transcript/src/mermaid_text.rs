//! String, quoting, label-cleaning, and statement-splitting helpers for Mermaid parsers.

use super::model::DiagramError;

/// Returns `true` when `text` contains a `$$...$$` display-math segment (unsupported natively).
pub(crate) fn has_latex_math(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'$'
            && bytes[i + 1] == b'$'
            && let Some(rel) = text[i + 2..].find("$$")
            && !text[i + 2..i + 2 + rel].trim().is_empty()
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Strips a case-insensitive ASCII prefix from `s`.
pub(crate) fn strip_ascii_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Strips a case-insensitive keyword that must be followed by whitespace or end-of-string.
pub(crate) fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let rest = strip_ascii_ci_prefix(s, kw)?;
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with(|c: char| c.is_ascii_whitespace()) {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Removes one matching pair of outer double quotes (or markdown-string `` "`...`" ``).
pub(crate) fn unquote(s: &str) -> String {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix("\"`").and_then(|r| r.strip_suffix("`\"")) {
        return inner.to_owned();
    }
    if let Some(inner) = t.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push(' '),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    t.to_owned()
}

/// Cleans a Mermaid node/edge/message label: unquotes, replaces `<br>` tags, decodes basic
/// entities, and rejects `$$TeX$$` math segments.
pub(crate) fn clean_label(raw: &str) -> Result<String, DiagramError> {
    let mut s = unquote(raw);
    if has_latex_math(&s) {
        return Err(DiagramError::UnsupportedMath);
    }
    for tag in ["<br/>", "<br />", "<br>", "<BR/>", "<BR />", "<BR>"] {
        if s.contains(tag) {
            s = s.replace(tag, "\n");
        }
    }
    if s.contains("\\n") {
        s = s.replace("\\n", "\n");
    }
    for (ent, rep) in [
        ("&quot;", "\""),
        ("#quot;", "\""),
        ("&apos;", "'"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&amp;", "&"),
        ("#35;", "#"),
        ("#59;", ";"),
        ("#40;", "("),
        ("#41;", ")"),
    ] {
        if s.contains(ent) {
            s = s.replace(ent, rep);
        }
    }
    Ok(s.trim().to_owned())
}

/// Splits a cleaned label into display lines (always at least one line).
pub(crate) fn split_label_lines(label: &str) -> Vec<&str> {
    let lines: Vec<&str> = label.split('\n').map(str::trim).collect();
    if lines.is_empty() { vec![""] } else { lines }
}

/// Parses an `accTitle:` / `accDescr:` accessibility line if present.
pub(crate) fn consume_metadata_line(
    line: &str,
    title: &mut Option<String>,
    in_acc_descr: &mut bool,
) -> bool {
    if *in_acc_descr {
        if line.contains('}') {
            *in_acc_descr = false;
        }
        return true;
    }
    if let Some(rest) = strip_ascii_ci_prefix(line, "accTitle:") {
        let t = unquote(rest.trim());
        if !t.is_empty() && title.is_none() {
            *title = Some(t);
        }
        return true;
    }
    if strip_ascii_ci_prefix(line, "accDescr:").is_some() {
        return true;
    }
    if let Some(rest) = strip_keyword(line, "accDescr")
        && rest.starts_with('{')
    {
        if !rest.contains('}') {
            *in_acc_descr = true;
        }
        return true;
    }
    false
}

/// Splits a line on `;` outside double quotes and brackets.
pub(crate) fn split_statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut start = 0;
    let mut in_quote = false;
    let mut depth_sq = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_brace = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_quote = true,
            b'[' => depth_sq += 1,
            b']' => depth_sq = depth_sq.saturating_sub(1),
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'{' => depth_brace += 1,
            b'}' => depth_brace = depth_brace.saturating_sub(1),
            b';' if depth_sq == 0 && depth_paren == 0 && depth_brace == 0 => {
                let piece = line[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Parses a single double-quoted string starting at `s[0] == '"'`, returning `(inner, rest)`.
pub(crate) fn parse_quoted(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            let full = &s[..i + 2];
            return Some((unquote(full), &rest[i + 1..]));
        }
        i += 1;
    }
    None
}

/// Splits at the first `:` that is not inside double quotes.
pub(crate) fn split_colon_outside_quotes(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut in_quote = false;
    let mut i = 0;
    while i < bytes.len() {
        if in_quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_quote = true;
        } else if bytes[i] == b':' {
            return Some((&s[..i], &s[i + 1..]));
        }
        i += 1;
    }
    None
}

/// Advance widths of `' '..='~'` in the bundled sans font, in thousandths of the font size.
const SANS: [u16; 95] = [
    229, 244, 370, 651, 656, 846, 781, 184, 339, 339, 310, 600, 197, 394, 188, 392, 614, 363, 550,
    574, 620, 587, 609, 554, 594, 609, 188, 197, 600, 600, 600, 529, 921, 703, 695, 771, 745, 622,
    612, 810, 779, 253, 395, 677, 555, 894, 771, 807, 659, 830, 706, 647, 610, 728, 710, 979, 705,
    670, 625, 358, 382, 358, 600, 459, 227, 610, 610, 562, 610, 538, 303, 592, 600, 233, 233, 552,
    233, 962, 600, 594, 610, 610, 366, 509, 359, 601, 524, 711, 554, 523, 501, 392, 273, 392, 600,
];
/// The same for its semibold weight.
const SANS_BOLD: [u16; 95] = [
    218, 261, 412, 668, 665, 855, 774, 202, 356, 356, 309, 600, 214, 409, 205, 427, 617, 401, 567,
    586, 637, 598, 622, 573, 602, 622, 205, 214, 600, 600, 600, 548, 908, 728, 701, 770, 750, 631,
    619, 814, 788, 280, 413, 708, 566, 908, 779, 805, 667, 837, 719, 659, 627, 733, 738, 1004, 745,
    706, 632, 371, 408, 371, 600, 467, 264, 627, 627, 572, 627, 561, 345, 609, 620, 260, 260, 592,
    260, 969, 620, 600, 627, 627, 392, 525, 389, 620, 558, 771, 597, 554, 520, 409, 288, 409, 600,
];
/// Advance of every character in the bundled monospace font.
const MONO: f32 = 0.6;

/// Width of `c` as a fraction of the font size.
pub(crate) fn char_width(c: char, mono: bool, bold: bool) -> f32 {
    if mono {
        return MONO;
    }
    let table = if bold { &SANS_BOLD } else { &SANS };
    let ascii = (c as usize)
        .checked_sub(32)
        .and_then(|i| table.get(i))
        .copied();
    match ascii {
        Some(w) => f32::from(w) / 1000.0,
        // Accented Latin letters are about as wide as their base letters.
        None if ('\u{a0}'..'\u{250}').contains(&c) => 0.85,
        None => 1.2,
    }
}
