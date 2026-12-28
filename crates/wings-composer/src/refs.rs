//! Inline reference chip highlighting, Space auto-chipping, single-Backspace chip
//! deletion, and Backspace path ascent for `@` and `/` directives.
use std::ops::Range;

use gpui::{Hsla, Rgba};
use wings_tokens::generated::colors;
use wings_ui::Theme;

/// Semantic highlight tone for an inline composer reference chip.
///
/// Resolved to foreground/background [`gpui::Hsla`] colors via
/// [`crate::view::chip_tone_colors`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChipTone {
    File,
    Folder,
    Url,
    Image,
    Tool,
    Line,
    Git,
    Terminal,
    Session,
    Command,
    Skill,
    Theme,
}

/// Resolves `styles.css` `[data-ref]` foreground ink and transparent background (no fill,
/// padding, or border), matching `wings-transcript/src/user_refs.rs`. Desktop `applyTheme` binds
/// `--theme-warm` to `c.primary`, so custom skins read `ui-accent-secondary` (`seed::PRIMARY`).
pub(crate) fn tone_colors(tone: ChipTone, theme: &Theme) -> (Hsla, Hsla) {
    let mix = |token: &str, pair| {
        let a = theme.token_rgba(token, pair);
        let b = theme.token_rgba("foreground", colors::FOREGROUND);
        let c = |x: f32, y: f32| x * 0.82 + y * 0.18;
        Rgba {
            r: c(a.r, b.r),
            g: c(a.g, b.g),
            b: c(a.b, b.b),
            a: c(a.a, b.a),
        }
        .into()
    };
    let fg = match tone {
        ChipTone::File | ChipTone::Folder | ChipTone::Line | ChipTone::Terminal => {
            theme.token_color("ui-text-secondary", colors::UI_TEXT_SECONDARY)
        }
        ChipTone::Url | ChipTone::Image | ChipTone::Session | ChipTone::Theme => {
            mix("ui-accent-secondary", colors::UI_ACCENT_SECONDARY)
        }
        ChipTone::Tool | ChipTone::Command => mix("ui-accent", colors::UI_ACCENT),
        ChipTone::Git | ChipTone::Skill if theme.has_custom_skin() => {
            mix("ui-accent-secondary", colors::UI_WARM)
        }
        ChipTone::Git | ChipTone::Skill => mix("ui-warm", colors::UI_WARM),
    };
    (fg, theme.transparent())
}

const REF_KINDS: &[(&str, ChipTone)] = &[
    ("@file:", ChipTone::File),
    ("@folder:", ChipTone::Folder),
    ("@url:", ChipTone::Url),
    ("@image:", ChipTone::Image),
    ("@tool:", ChipTone::Tool),
    ("@line:", ChipTone::Line),
    ("@terminal:", ChipTone::Terminal),
    ("@session:", ChipTone::Session),
];

const KNOWN_REF_KINDS: &[&str] = &[
    "file:",
    "folder:",
    "url:",
    "image:",
    "tool:",
    "line:",
    "terminal:",
    "session:",
    "git:",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChipSpan {
    pub range: Range<usize>,
    pub tone: ChipTone,
}

/// A single plain-text or inline-chip segment within one line of a composer draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextSegment<'a> {
    Plain(&'a str),
    Chip(&'a str, ChipTone),
}

/// Splits `text` on `'\n'` and maps each line into plain and [`ChipSpan`] segments,
/// preserving leading slash-command detection and `@kind:value` chips across lines.
pub(crate) fn split_chip_lines(text: &str) -> Vec<Vec<TextSegment<'_>>> {
    let spans = chip_spans(text);
    let mut lines = Vec::new();
    let mut span_idx = 0usize;
    let mut line_start = 0usize;
    for raw_line in text.split('\n') {
        let line_end = line_start + raw_line.len();
        let mut segments = Vec::new();
        let mut cursor = line_start;
        while span_idx < spans.len() && spans[span_idx].range.start < line_end {
            let span = &spans[span_idx];
            let seg_start = span.range.start.max(line_start);
            let seg_end = span.range.end.min(line_end);
            if seg_start > cursor {
                segments.push(TextSegment::Plain(&text[cursor..seg_start]));
            }
            if seg_end > seg_start {
                segments.push(TextSegment::Chip(&text[seg_start..seg_end], span.tone));
            }
            cursor = seg_end;
            if span.range.end <= line_end {
                span_idx += 1;
            } else {
                break;
            }
        }
        if cursor < line_end {
            segments.push(TextSegment::Plain(&text[cursor..line_end]));
        }
        lines.push(segments);
        line_start = line_end + 1;
    }
    lines
}

fn ref_value_len(after: &str) -> usize {
    // Match `28e866ada7` `reference-kinds.ts:144`: single-line backtick, double-, or
    // single-quoted value tried before bare `\S+` so spaces survive and unclosed quotes
    // never swallow subsequent lines.
    if let Some(quote) = after
        .bytes()
        .next()
        .filter(|&b| matches!(b, b'`' | b'"' | b'\''))
    {
        let rest = &after[1..];
        if let Some(close) = rest.bytes().position(|b| b == quote || b == b'\n')
            && close > 0
            && rest.as_bytes()[close] == quote
        {
            return close + 2;
        }
    }
    after.find(char::is_whitespace).unwrap_or(after.len())
}

/// Find all inline directive chips (`WIRE_REFERENCE_KINDS` and known zero-arg slash tokens)
/// for live editing, where a trailing slash token without following whitespace stays plain.
pub fn chip_spans(text: &str) -> Vec<ChipSpan> {
    chip_spans_with_options(text, false)
}

/// Find all inline directive chips matching Desktop `rich-editor.ts` / `slash-refs.ts`.
///
/// When `trailing_committed` is `true` (inert text such as static fallback, paste, or restored
/// draft), a trailing known zero-arg slash token at end-of-text also hydrates. `@diff`,
/// `@staged`, `@git:`, and unknown `@kind:` tokens stay plain text to match `WIRE_REFERENCE_KINDS`.
pub fn chip_spans_with_options(text: &str, trailing_committed: bool) -> Vec<ChipSpan> {
    if !text.contains('@') && !text.contains('/') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();

    // 1. `@kind:value` wire references (win overlaps against `/` inside quoted values).
    if text.contains('@') {
        let mut i = 0;
        while i < len {
            if bytes[i] == b'@' {
                let preceded_ok = i == 0
                    || text[..i]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace);
                if preceded_ok {
                    let rem = &text[i..];
                    if let Some(&(prefix, tone)) =
                        REF_KINDS.iter().find(|(p, _)| rem.starts_with(p))
                    {
                        let after = &rem[prefix.len()..];
                        let val_end = ref_value_len(after);
                        if val_end > 0 {
                            let end = i + prefix.len() + val_end;
                            out.push(ChipSpan {
                                range: i..end,
                                tone,
                            });
                            i = end;
                            continue;
                        }
                    }
                }
            }
            i += 1;
            while i < len && !text.is_char_boundary(i) {
                i += 1;
            }
        }
    }

    // 2. Known zero-arg slash commands (leading only) and skills (anywhere on token boundary).
    if text.contains('/') {
        let ref_count = out.len();
        let trimmed_start = text.len() - text.trim_start().len();
        let mut ref_idx = 0usize;
        let mut i = 0;
        while i < len {
            if bytes[i] == b'/' {
                while ref_idx < ref_count && out[ref_idx].range.end <= i {
                    ref_idx += 1;
                }
                let inside_ref = ref_idx < ref_count && out[ref_idx].range.start <= i;
                let preceded_ok = !inside_ref
                    && (i == 0
                        || text[..i]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace));
                if preceded_ok {
                    let after = &bytes[i + 1..];
                    if let Some(&first) = after.first()
                        && first.is_ascii_alphabetic()
                    {
                        let mut k = 1;
                        while k < after.len()
                            && (after[k].is_ascii_alphanumeric()
                                || after[k] == b'_'
                                || after[k] == b'-')
                        {
                            k += 1;
                        }
                        let end = i + 1 + k;
                        let continues_path = bytes.get(end) == Some(&b'/');
                        let committed = match bytes.get(end) {
                            None => trailing_committed,
                            Some(_) => text[end..].chars().next().is_some_and(char::is_whitespace),
                        };
                        if !continues_path && committed {
                            let invocation = i == trimmed_start;
                            if let Some(kind) =
                                crate::ref_catalog::lookup_chippable(&text[i..end], invocation)
                            {
                                let tone = match kind {
                                    crate::ref_catalog::SlashKind::Command => ChipTone::Command,
                                    crate::ref_catalog::SlashKind::Skill => ChipTone::Skill,
                                    crate::ref_catalog::SlashKind::Theme => ChipTone::Theme,
                                };
                                out.push(ChipSpan {
                                    range: i..end,
                                    tone,
                                });
                                i = end;
                                continue;
                            }
                        }
                    }
                }
            }
            i += 1;
            while i < len && !text.is_char_boundary(i) {
                i += 1;
            }
        }
        if out.len() > ref_count && ref_count > 0 {
            out.sort_unstable_by_key(|s| s.range.start);
        }
    }
    out
}

/// If the caret is immediately after a directive chip (or chip + single space),
/// return the full byte range to erase on a single Backspace.
pub fn delete_chip_before_caret(text: &str, caret: usize) -> Option<Range<usize>> {
    let spans = chip_spans(text);
    for span in spans {
        if span.range.end == caret {
            return Some(span.range);
        }
        if span.range.end + 1 == caret && text.as_bytes().get(span.range.end) == Some(&b' ') {
            return Some(span.range.start..caret);
        }
    }
    None
}

/// If Backspace is pressed at the end of a `@path/` token, ascend one segment.
pub fn ascend_path_before_caret(text: &str, caret: usize) -> Option<(Range<usize>, String)> {
    if caret == 0 || !text.is_char_boundary(caret) || !text[..caret].ends_with('/') {
        return None;
    }
    let before = &text[..caret];
    let token_start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    let inner = token.strip_prefix('@')?;
    let trimmed = inner.trim_end_matches('/');
    let replacement = match trimmed.rfind('/') {
        Some(slash) => format!("@{}/", &trimmed[..slash]),
        None => "@".to_owned(),
    };
    Some((token_start..caret, replacement))
}

/// On plain Space, auto-chip a typed bare URL (`https://...`) or bare `@path/to/item`.
pub fn auto_chip_on_space(text: &str, caret: usize) -> Option<(Range<usize>, String)> {
    if caret == 0 || !text.is_char_boundary(caret) {
        return None;
    }
    let before = &text[..caret];
    let token_start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let token = &before[token_start..];
    if token.is_empty() {
        return None;
    }
    if token.starts_with("http://") || token.starts_with("https://") {
        let linked = linkify_urls(token);
        if linked != token {
            return Some((token_start..caret, format!("{linked} ")));
        }
    }
    if token.starts_with('@') && token.contains('/') {
        let promoted = pathify_refs(token);
        if promoted != token {
            return Some((token_start..caret, format!("{promoted} ")));
        }
    }
    None
}

fn split_url_tail(raw: &str) -> (&str, &str) {
    let mut end = raw.len();
    while end > 0 {
        let b = raw.as_bytes()[end - 1];
        if matches!(b, b',' | b'.' | b';' | b':' | b'!' | b'?') {
            end -= 1;
        } else {
            break;
        }
    }
    let mut url = &raw[..end];
    if url.ends_with(')') {
        let opens = url.bytes().filter(|&b| b == b'(').count();
        let mut closes = url.bytes().filter(|&b| b == b')').count();
        while closes > opens && url.ends_with(')') {
            url = &url[..url.len() - 1];
            closes -= 1;
        }
    }
    (url, &raw[url.len()..])
}

fn has_http_url_host(candidate: &str) -> bool {
    let (candidate, _) = split_url_tail(candidate);
    url::Url::parse(candidate)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

fn needs_quoting(value: &str) -> bool {
    value.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`'
            )
    })
}

/// Formats a reference value for `@kind:value` serialization (`28e866ada7`
/// `directive-text.tsx:154-175`). Quotes values containing whitespace, brackets,
/// or quote characters, and quotes trailing `[,.;!?]` for `"file"` / `"folder"`
/// so literal path endings are not stripped as sentence punctuation.
pub(crate) fn format_ref_value(value: &str, kind: Option<&str>) -> String {
    let literal_ending =
        matches!(kind, Some("file" | "folder")) && value.ends_with([',', '.', ';', '!', '?']);
    if !needs_quoting(value) && !literal_ending {
        return value.to_owned();
    }
    if !value.contains('`') {
        return format!("`{value}`");
    }
    if !value.contains('"') {
        return format!("\"{value}\"");
    }
    if !value.contains('\'') {
        return format!("'{value}'");
    }
    value.to_owned()
}

fn protected_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();

    // Fenced code blocks (``` or ~~~) and inline backtick spans.
    let mut i = 0;
    while i < len {
        if (i == 0 || bytes[i - 1] == b'\n')
            && (text[i..].starts_with("```") || text[i..].starts_with("~~~"))
        {
            let marker = bytes[i];
            let start = i;
            let mut mlen = 0;
            while i + mlen < len && bytes[i + mlen] == marker {
                mlen += 1;
            }
            let line_end = text[i..].find('\n').map_or(len, |n| i + n + 1);
            let mut cur = line_end;
            let mut closed = len;
            while cur < len {
                let next_nl = text[cur..].find('\n').map_or(len, |n| cur + n + 1);
                let line = text[cur..next_nl].trim();
                if line.len() >= mlen && line.bytes().all(|b| b == marker) {
                    closed = next_nl;
                    break;
                }
                cur = next_nl;
            }
            ranges.push(start..closed);
            i = closed;
            continue;
        }
        if bytes[i] == b'`' && (i == 0 || bytes[i - 1] != b'\\') {
            let start = i;
            let mut mlen = 0;
            while i + mlen < len && bytes[i + mlen] == b'`' {
                mlen += 1;
            }
            let mut cur = i + mlen;
            let mut closed = len;
            while cur < len {
                if bytes[cur] == b'`' && bytes[cur - 1] != b'\\' {
                    let mut clen = 0;
                    while cur + clen < len && bytes[cur + clen] == b'`' {
                        clen += 1;
                    }
                    if clen == mlen {
                        closed = cur + clen;
                        break;
                    }
                    cur += clen;
                } else {
                    cur += 1;
                }
            }
            ranges.push(start..closed);
            i = closed;
            continue;
        }
        i += 1;
    }

    // Markdown link destinations `[label](dest)`.
    let mut pos = 0;
    let mut has_open_bracket = false;
    while let Some(rel) = text[pos..].find("](") {
        let close_bracket = pos + rel;
        if let Some(nl) = text[pos..close_bracket].rfind('\n') {
            has_open_bracket = text[pos + nl + 1..close_bracket].contains('[');
        } else if !has_open_bracket {
            has_open_bracket = text[pos..close_bracket].contains('[');
        }
        if has_open_bracket {
            let dest_start = close_bracket + 2;
            let mut depth = 1usize;
            let mut cur = dest_start;
            while cur < len && bytes[cur] != b'\n' && depth > 0 {
                if bytes[cur] == b'(' {
                    depth += 1;
                } else if bytes[cur] == b')' {
                    depth -= 1;
                }
                cur += 1;
            }
            ranges.push(dest_start..cur);
            pos = cur;
        } else {
            pos = close_bracket + 2;
        }
    }

    ranges.sort_unstable_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

fn in_ranges(ranges: &[Range<usize>], idx: usize) -> bool {
    let i = ranges.partition_point(|r| r.start <= idx);
    i.checked_sub(1).is_some_and(|k| idx < ranges[k].end)
}

/// Promotes bare `http(s)://` URLs and `@path` tokens into inline reference syntax
/// (`@url:...`, `@file:...`, `@folder:...`), matching Hermes Desktop's
/// `pathifyRefs(linkifyUrls(text))` in `paste-to-focus.ts`.
pub fn promote_pasted_refs(text: &str) -> String {
    pathify_refs(&linkify_urls(text))
}

fn linkify_urls(text: &str) -> String {
    if !text.contains("http://") && !text.contains("https://") {
        return text.to_owned();
    }
    let protected = protected_ranges(text);
    let mut out = String::with_capacity(text.len() + 16);
    let mut cursor = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &text[i..];
        let is_url = rem.starts_with("https://") || rem.starts_with("http://");
        if is_url {
            let before = &text[..i];
            let already_ref = before.ends_with("@url:")
                || before.ends_with("@url:`")
                || before.ends_with("@url:\"")
                || before.ends_with("@url:'");
            if !already_ref && !in_ranges(&protected, i) {
                let end = rem
                    .find(|c: char| {
                        c.is_whitespace()
                            || matches!(c, '<' | '>' | '[' | ']' | '{' | '}' | '"' | '\'' | '`')
                    })
                    .map_or(bytes.len(), |n| i + n);
                let raw = &text[i..end];
                let (url, _) = split_url_tail(raw);
                if has_http_url_host(url) {
                    out.push_str(&text[cursor..i]);
                    out.push_str("@url:");
                    out.push_str(&format_ref_value(url, Some("url")));
                    cursor = i + url.len();
                    i = cursor;
                    continue;
                }
                i = end;
                continue;
            }
        }
        i += 1;
        while i < bytes.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn bare_path_ref(path: &str) -> Option<String> {
    let is_folder = path.ends_with('/');
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let kind = if is_folder { "folder" } else { "file" };
    Some(format!("@{kind}:{}", format_ref_value(trimmed, Some(kind))))
}

fn pathify_refs(text: &str) -> String {
    if !text.contains('@') {
        return text.to_owned();
    }
    let protected = protected_ranges(text);
    let mut out = String::with_capacity(text.len() + 16);
    let mut cursor = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && !in_ranges(&protected, i) {
            let preceded_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap_or(' ');
                !(prev.is_alphanumeric() || matches!(prev, '_' | '@' | '/'))
            };
            if preceded_ok {
                let after = &text[i + 1..];
                let end_rel = after
                    .find(|c: char| c.is_whitespace() || c == '@' || c == ':')
                    .unwrap_or(after.len());
                let token = &after[..end_rel];
                let is_known_kind = KNOWN_REF_KINDS.iter().any(|k| after.starts_with(k));
                if !is_known_kind
                    && token.contains('/')
                    && let Some(promoted) = bare_path_ref(token)
                {
                    out.push_str(&text[cursor..i]);
                    out.push_str(&promoted);
                    cursor = i + 1 + end_rel;
                    i = cursor;
                    continue;
                }
            }
        }
        i += 1;
        while i < bytes.len() && !text.is_char_boundary(i) {
            i += 1;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
#[path = "refs_tests.rs"]
mod tests;
