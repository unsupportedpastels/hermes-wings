//! Inline transcript directives of the form `::name{key="value"}`.
//!
//! Only `::preview{file="…"}` is claimed. Every other or malformed directive stays exactly the
//! prose it was written as. Attributes are untrusted model output.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::markdown::{Block, Inline, parse_inlines};
use crate::raw_html::{code_span_end, code_tag_end};

/// Longest accepted `{…}` attribute body, in characters.
pub const DIRECTIVE_BODY_MAX: usize = 2048;
/// Longest paragraph scanned for directives, in characters.
pub const MAX_PARAGRAPH_LEN: usize = 4800;
/// Smallest reserved preview height in logical pixels.
pub const MIN_FRAME_HEIGHT: u32 = 120;
/// Largest reserved preview height in logical pixels.
pub const MAX_FRAME_HEIGHT: u32 = 1200;
/// The one directive name rendered as a card.
pub const PREVIEW_DIRECTIVE: &str = "preview";
const MAX_NAME_LEN: usize = 64;
/// Block marker. Parsed footnote ids can never contain `]`, so authored text cannot forge it.
const DIRECTIVE_MARK: &str = "]directive";

/// One parsed directive with lowercase attribute keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptDirective {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    /// Directive text exactly as written.
    pub source: String,
}

/// Ordered piece of a paragraph containing at least one directive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectiveSegment<'a> {
    Prose(&'a str),
    Directive(TranscriptDirective),
}

fn exceeds_chars(text: &str, max: usize) -> bool {
    text.len() > max && text.chars().nth(max).is_some()
}

fn unwrap_autolink(value: &str) -> &str {
    value
        .strip_prefix('<')
        .and_then(|v| v.strip_suffix('>'))
        .filter(|v| {
            let scheme = v.split_once("://").map_or("", |(s, _)| s);
            (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
                && !v.contains(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))
        })
        .unwrap_or(value)
}

/// Reads a quoted string starting at byte 0 (`"` or `'`), unescaping `\\` and the active quote.
fn take_quoted(value: &str, quote: u8) -> Option<(String, &str)> {
    let bytes = value.as_bytes();
    let (mut out, mut i, mut start) = (String::new(), 1, 1);
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() && (bytes[i + 1] == b'\\' || bytes[i + 1] == quote) {
            out.push_str(&value[start..i]);
            out.push(bytes[i + 1] as char);
            i += 2;
            start = i;
        } else if b == quote {
            out.push_str(&value[start..i]);
            return Some((out, &value[i + 1..]));
        } else {
            i += 1;
        }
    }
    None
}

/// Finds the matching `}` for an attribute body, honoring quoted strings and rejecting nested `{`
/// or unterminated quotes.
fn find_brace_end(open: &str) -> Option<usize> {
    let (bytes, mut i, mut quote) = (open.as_bytes(), 0, None);
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q)
                if b == b'\\'
                    && i + 1 < bytes.len()
                    && (bytes[i + 1] == b'\\' || bytes[i + 1] == q) =>
            {
                i += 2;
                continue;
            }
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'{' => return None,
                b'}' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// Collects quoted `key="value"` / `key='value'` pairs; unquoted values are ignored.
fn parse_attrs(body: &str) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    let mut rest = body;
    while let Some(eq) = rest.find('=') {
        let (head, value) = (&rest[..eq], &rest[eq + 1..]);
        let key_at = head
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .map_or(0, |i| {
                i + head[i..].chars().next().map_or(1, char::len_utf8)
            });
        let key = &head[key_at..];
        let quoted = value
            .as_bytes()
            .first()
            .copied()
            .filter(|b| matches!(b, b'"' | b'\''))
            .and_then(|q| take_quoted(value, q));
        let Some((val, tail)) = quoted else {
            rest = value;
            continue;
        };
        if key.starts_with(|c: char| c.is_ascii_alphabetic()) && key.len() <= MAX_NAME_LEN {
            attrs.insert(key.to_ascii_lowercase(), unwrap_autolink(&val).to_owned());
        }
        rest = tail;
    }
    attrs
}

/// Parses a directive starting exactly at the beginning of `rest`, returning its byte length.
fn parse_at(rest: &str) -> Option<(TranscriptDirective, usize)> {
    let after = rest.strip_prefix("::")?;
    let name_len = after
        .bytes()
        .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        .count();
    let name = &after[..name_len];
    if name_len > MAX_NAME_LEN || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return None;
    }
    let tail = &after[name_len..];
    let (attrs, len) = if let Some(open) = tail.strip_prefix('{') {
        let end = find_brace_end(open)?;
        if exceeds_chars(&open[..end], DIRECTIVE_BODY_MAX) {
            return None;
        }
        (parse_attrs(&open[..end]), 2 + name_len + 1 + end + 1)
    } else if tail.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    } else {
        (BTreeMap::new(), 2 + name_len)
    };
    let directive = TranscriptDirective {
        name: name.to_owned(),
        attrs,
        source: rest[..len].to_owned(),
    };
    Some((directive, len))
}

/// Finds directives that start a word outside inline code spans and inline HTML code tags.
fn find_directives(text: &str) -> Vec<(Range<usize>, TranscriptDirective)> {
    if !text.contains("::") || exceeds_chars(text, MAX_PARAGRAPH_LEN) {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let (mut out, mut i, mut word_start, mut html_tags) = (Vec::new(), 0, true, None);
    while let Some(ch) = text[i..].chars().next() {
        if ch == '\\' && i + 1 < bytes.len() && b"\\*_`$[]()#~!|<>\n".contains(&bytes[i + 1]) {
            word_start = bytes[i + 1] == b'\n';
            i += 2;
            continue;
        }
        if ch == '`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            i = code_span_end(bytes, i, bytes.len()).unwrap_or(i + run);
            word_start = false;
            continue;
        }
        if ch == '<'
            && let Some(end) = code_tag_end(text, i, &mut html_tags)
        {
            i = end;
            word_start = false;
            continue;
        }
        if word_start && let Some((directive, len)) = parse_at(&text[i..]) {
            out.push((i..i + len, directive));
            i += len;
            word_start = false;
            continue;
        }
        word_start = ch.is_whitespace();
        i += ch.len_utf8();
    }
    out
}

/// Splits a paragraph into prose and directives in source order; `None` without a directive.
pub fn segment_transcript_directives(text: &str) -> Option<Vec<DirectiveSegment<'_>>> {
    let found = find_directives(text);
    if found.is_empty() {
        return None;
    }
    let (mut out, mut cursor) = (Vec::new(), 0);
    for (range, directive) in found {
        if range.start > cursor {
            out.push(DirectiveSegment::Prose(&text[cursor..range.start]));
        }
        cursor = range.end;
        out.push(DirectiveSegment::Directive(directive));
    }
    if cursor < text.len() {
        out.push(DirectiveSegment::Prose(&text[cursor..]));
    }
    Some(out)
}

/// Returns the non-blank `file` attribute of a claimed preview directive.
pub fn preview_file(directive: &TranscriptDirective) -> Option<&str> {
    (directive.name == PREVIEW_DIRECTIVE)
        .then(|| directive.attrs.get("file"))?
        .map(|f| f.trim())
        .filter(|f| !f.is_empty() && !f.chars().any(char::is_control))
}

/// Parses an integer-only `height` attribute, clamped to the supported frame range.
pub fn directive_frame_height(raw: Option<&str>) -> Option<u32> {
    let raw = raw?.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let height = raw.parse().unwrap_or(MAX_FRAME_HEIGHT);
    Some(height.clamp(MIN_FRAME_HEIGHT, MAX_FRAME_HEIGHT))
}

/// Returns `true` for `.html`, `.htm`, and `.xhtml` file names (ASCII case-insensitive).
pub fn is_html_file(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            ["html", "htm", "xhtml"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
}

fn push_prose(blocks: &mut Vec<Block>, text: &str) {
    if !text.trim().is_empty() {
        blocks.push(Block::Paragraph(parse_inlines(text.trim())));
    }
}

/// Appends a paragraph, lifting claimed preview directives into their own blocks.
pub(crate) fn push_paragraph(blocks: &mut Vec<Block>, text: &str) {
    let mut cursor = 0;
    for (range, directive) in find_directives(text) {
        if preview_file(&directive).is_none() {
            continue;
        }
        push_prose(blocks, &text[cursor..range.start]);
        cursor = range.end;
        blocks.push(Block::Footnote {
            id: DIRECTIVE_MARK.to_owned(),
            inlines: vec![Inline::Text(directive.source)],
        });
    }
    if cursor == 0 {
        blocks.push(Block::Paragraph(parse_inlines(text)));
    } else {
        push_prose(blocks, &text[cursor..]);
    }
}

/// Recovers the directive carried by `block`; `None` for every other block.
pub(crate) fn directive_from_block(block: &Block) -> Option<TranscriptDirective> {
    let Block::Footnote { id, inlines } = block else {
        return None;
    };
    match inlines.as_slice() {
        [Inline::Text(source)] if id == DIRECTIVE_MARK => parse_at(source).map(|(d, _)| d),
        _ => None,
    }
}

#[cfg(test)]
#[path = "directives_tests.rs"]
mod tests;
