//! Allowlisted raw HTML for assistant markdown, mapped onto native transcript blocks.
//!
//! Nothing here executes or forwards markup: elements that could run code or load content are
//! removed with their bodies, a small allowlist maps to existing [`Block`] / [`Inline`] nodes,
//! and every other tag stays visible as literal text. Fenced code and inline code spans are
//! never touched. All scans are single forward passes.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;

use crate::link_card_parts::is_http_url;
use crate::markdown::{
    Block, Inline, ListItem, MAX_BLOCKQUOTE_DEPTH, classify_link, is_fence_close, list_marker_col,
    parse_fence_open, parse_inlines, parse_inlines_depth, parse_lines_depth, push_text,
    strip_indent3,
};
use crate::math::render_latex_math;
use crate::selection_overlay::flatten_inline_plain;

/// Open elements tolerated before the remaining tags are escaped to literal text.
pub(crate) const MAX_HTML_DEPTH: usize = 300;
/// Nested block elements mapped to native blocks before falling back to inline handling.
const MAX_BLOCK_DEPTH: usize = 8;
const MAX_DETAILS_DEPTH: usize = 4;
const MAX_FORMAT_DEPTH: usize = 4;
const MAX_TAG_BYTES: usize = 4096;

const VOID_ELEMENTS: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const DROPPED: [&str; 11] = [
    "script", "style", "iframe", "object", "embed", "applet", "form", "template", "noscript",
    "svg", "math",
];
const UNWRAPPED: [&str; 11] = [
    "span", "mark", "small", "u", "p", "div", "section", "article", "center", "details", "summary",
];

thread_local! {
    static INLINE_HTML: Cell<bool> = const { Cell::new(false) };
}

/// Enables allowlisted inline HTML for the duration of one document parse.
struct InlineHtmlScope(bool);

impl InlineHtmlScope {
    fn enter() -> Self {
        Self(INLINE_HTML.with(|f| f.replace(true)))
    }
}

impl Drop for InlineHtmlScope {
    fn drop(&mut self) {
        INLINE_HTML.with(|f| f.set(self.0));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagKind {
    Open,
    Close,
    SelfClosing,
    /// Comment or unsafe element, including its body.
    Dropped,
}

#[derive(Clone, Debug)]
struct Tag {
    pos: usize,
    end: usize,
    name: String,
    kind: TagKind,
}

/// Returns the end of the code span opening at `at`, searching no further than `limit`.
pub(crate) fn code_span_end(bytes: &[u8], at: usize, limit: usize) -> Option<usize> {
    let run_at = |i: usize| bytes[i..limit].iter().take_while(|&&b| b == b'`').count();
    let open = run_at(at);
    let mut i = at + open;
    while i < limit {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let run = run_at(i);
        i += run;
        if run == open {
            return Some(i);
        }
    }
    None
}

fn strip_quotes(mut line: &str, max: usize) -> (usize, &str) {
    let mut n = 0;
    while n < max
        && let Some(rest) = strip_indent3(line).and_then(|t| t.strip_prefix('>'))
    {
        line = rest.strip_prefix(' ').unwrap_or(rest);
        n += 1;
    }
    (n, line)
}

fn strip_cols(line: &str, target: usize) -> Option<(usize, &str)> {
    let (mut col, mut idx, bytes) = (0, 0, line.as_bytes());
    while idx < bytes.len() && col < target {
        col += match bytes[idx] {
            b' ' => 1,
            b'\t' => 4 - (col % 4),
            _ => return None,
        };
        idx += 1;
        if col > target {
            return Some((col - target, &line[idx..]));
        }
    }
    (col >= target).then_some((0, &line[idx..]))
}

fn deindent3(line: &str, extra: usize) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (extra + line.len() - trimmed.len() <= 3).then_some(trimmed)
}

fn next_line(src: &str, from: usize) -> usize {
    src[from..].find('\n').map_or(src.len(), |n| from + n + 1)
}

/// Updates open list indentation and returns the offset after a fence opening at `at`, if any.
pub(crate) fn step_line_fence(
    src: &str,
    at: usize,
    list_cols: &mut Vec<(usize, usize)>,
) -> Option<usize> {
    let mut pos = next_line(src, at);
    let raw = src[at..pos].trim_end_matches(['\r', '\n']);
    let (quotes, rest) = strip_quotes(raw, MAX_BLOCKQUOTE_DEPTH);
    if rest.trim().is_empty() {
        list_cols.retain(|&(q, _)| q <= quotes);
        return None;
    }
    list_cols.retain(|&(q, col)| q == quotes && strip_cols(rest, col).is_some());
    let base_col = list_cols.last().map_or(0, |&(_, col)| col);
    let (extra, inner) = strip_cols(rest, base_col)?;
    if let Some((ch, run, _)) = deindent3(inner, extra).and_then(parse_fence_open) {
        while pos < src.len() {
            let next = next_line(src, pos);
            let line = src[pos..next].trim_end_matches(['\r', '\n']);
            let (q, body) = strip_quotes(line, quotes);
            if q < quotes {
                return Some(pos);
            }
            if !body.trim().is_empty() {
                let Some((ex, inner)) = strip_cols(body, base_col) else {
                    return Some(pos);
                };
                if deindent3(inner, ex).is_some_and(|t| is_fence_close(t, ch, run)) {
                    return Some(next);
                }
            }
            pos = next;
        }
        return Some(src.len());
    }
    if extra == 0 {
        list_cols.extend(list_marker_col(inner).map(|rel| (quotes, base_col + rel)));
    }
    None
}

fn name_len(rest: &str) -> usize {
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return 0;
    }
    rest.bytes()
        .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .count()
}

/// Reads one syntactically complete tag at `pos`, honoring quoted attribute values.
fn read_tag(src: &str, pos: usize) -> Option<Tag> {
    let bytes = src.as_bytes();
    let close = bytes.get(pos + 1) == Some(&b'/');
    let start = pos + 1 + usize::from(close);
    let name_end = start + name_len(src.get(start..)?);
    if name_end == start {
        return None;
    }
    let next = *bytes.get(name_end)?;
    if !(next.is_ascii_whitespace() || matches!(next, b'/' | b'>')) {
        return None;
    }
    let (mut i, mut quote) = (name_end, None);
    let limit = bytes.len().min(pos + MAX_TAG_BYTES);
    while i < limit {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'<' => return None,
                b'>' => {
                    let kind = if close {
                        TagKind::Close
                    } else if bytes[i - 1] == b'/' {
                        TagKind::SelfClosing
                    } else {
                        TagKind::Open
                    };
                    return Some(Tag {
                        pos,
                        end: i + 1,
                        name: src[start..name_end].to_ascii_lowercase(),
                        kind,
                    });
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// Finds the end of an unsafe element whose body starts at `from`.
///
/// Unbalanced nesting removes through the last closing tag so repeated input stays linear.
fn dropped_end(src: &str, from: usize, name: &str) -> Option<usize> {
    let raw_text = matches!(name, "script" | "style" | "iframe" | "noscript");
    let is_name = |at: usize| {
        let end = at + name.len();
        src.get(at..end)
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
            && !src[end..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
    };
    let (mut depth, mut pos, mut last) = (1usize, from, None);
    while let Some(rel) = src[pos..].find('<') {
        let at = pos + rel;
        pos = at + 1;
        if src[pos..].starts_with('/') && is_name(pos + 1) {
            let end = pos + src[pos..].find('>')? + 1;
            (last, pos) = (Some(end), end);
            depth -= 1;
            if raw_text || depth == 0 {
                break;
            }
        } else if !raw_text && is_name(pos) {
            depth += 1;
        }
    }
    last
}

/// Collects tags in source order, skipping escapes, code spans, and (with `fences`) code fences.
fn scan_tags(src: &str, fences: bool) -> Vec<Tag> {
    let bytes = src.as_bytes();
    let (mut tags, mut i, mut line_start) = (Vec::new(), 0, true);
    let (mut para_end, mut open_runs, mut list_cols) = (0usize, Vec::<usize>::new(), Vec::new());
    let (mut no_comment_end, mut unclosed) = (false, Vec::<String>::new());
    while i < bytes.len() {
        if line_start
            && fences
            && let Some(end) = step_line_fence(src, i, &mut list_cols)
        {
            i = end;
            continue;
        }
        line_start = bytes[i] == b'\n';
        match bytes[i] {
            b'\\' => {
                i += if bytes.get(i + 1) == Some(&b'\n') {
                    1
                } else {
                    2
                }
            }
            b'`' => {
                if i >= para_end {
                    para_end = src[i..].find("\n\n").map_or(src.len(), |n| i + n);
                    open_runs.clear();
                }
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let end = (!open_runs.contains(&run))
                    .then(|| code_span_end(bytes, i, para_end))
                    .flatten();
                if end.is_none() {
                    open_runs.push(run);
                }
                i = end.unwrap_or(i + run);
            }
            b'<' if src[i..].starts_with("<!--") => {
                let end = (!no_comment_end)
                    .then(|| src[i + 4..].find("-->").map(|n| i + 4 + n + 3))
                    .flatten();
                no_comment_end |= end.is_none();
                if let Some(end) = end {
                    tags.push(Tag {
                        pos: i,
                        end,
                        name: String::new(),
                        kind: TagKind::Dropped,
                    });
                }
                i = end.unwrap_or(i + 4);
            }
            b'<' => {
                let Some(mut tag) = read_tag(src, i) else {
                    i += 1;
                    continue;
                };
                if tag.kind != TagKind::Close && DROPPED.contains(&tag.name.as_str()) {
                    let body_end = if tag.name == "embed" || tag.kind == TagKind::SelfClosing {
                        Some(tag.end)
                    } else if unclosed.contains(&tag.name) {
                        None
                    } else {
                        dropped_end(src, tag.end, &tag.name)
                    };
                    match body_end {
                        Some(end) => (tag.end, tag.kind) = (end, TagKind::Dropped),
                        // Prose that merely names a tag must not lose the rest of the message.
                        None => unclosed.push(tag.name.clone()),
                    }
                }
                i = tag.end;
                tags.push(tag);
            }
            _ => i += 1,
        }
    }
    tags
}

fn is_void(tag: &Tag) -> bool {
    tag.kind == TagKind::SelfClosing || VOID_ELEMENTS.contains(&tag.name.as_str())
}

/// Pairs each opening tag with its closing tag (and back) by index.
fn pair_tags(tags: &[Tag]) -> Vec<Option<usize>> {
    let mut pairs = vec![None; tags.len()];
    let mut open: HashMap<&str, Vec<usize>> = HashMap::new();
    for (idx, tag) in tags.iter().enumerate() {
        match tag.kind {
            TagKind::Open if !is_void(tag) => open.entry(&tag.name).or_default().push(idx),
            TagKind::Close => {
                if let Some(start) = open.get_mut(tag.name.as_str()).and_then(Vec::pop) {
                    (pairs[start], pairs[idx]) = (Some(idx), Some(start));
                }
            }
            _ => {}
        }
    }
    pairs
}

/// Removes comments and unsafe elements together with their bodies.
pub(crate) fn strip_unsafe_html(src: &str) -> Cow<'_, str> {
    if !src.contains('<') {
        return Cow::Borrowed(src);
    }
    let (mut out, mut cursor) = (String::new(), 0);
    for tag in scan_tags(src, true) {
        if tag.kind == TagKind::Dropped {
            out.push_str(&src[cursor..tag.pos]);
            cursor = tag.end;
        }
    }
    if cursor == 0 {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[cursor..]);
    Cow::Owned(out)
}

/// Escapes every tag from the first one nested deeper than [`MAX_HTML_DEPTH`] onward, so
/// degenerate tag spam renders as readable text instead of growing parser state.
pub(crate) fn clamp_html_nesting_depth(src: &str) -> Cow<'_, str> {
    if src.bytes().filter(|&b| b == b'<').count() <= MAX_HTML_DEPTH {
        return Cow::Borrowed(src);
    }
    let tags = scan_tags(src, true);
    let mut stack: Vec<&str> = Vec::new();
    let overflow = tags.iter().position(|tag| {
        match tag.kind {
            TagKind::Open if !is_void(tag) => stack.push(&tag.name),
            TagKind::Close => {
                if let Some(at) = stack.iter().rposition(|n| *n == tag.name) {
                    stack.truncate(at);
                }
            }
            _ => {}
        }
        stack.len() > MAX_HTML_DEPTH
    });
    let Some(first) = overflow else {
        return Cow::Borrowed(src);
    };
    let (mut out, mut cursor) = (String::with_capacity(src.len() + tags.len() - first), 0);
    for tag in &tags[first..] {
        out.push_str(&src[cursor..tag.pos]);
        out.push('\\');
        cursor = tag.pos;
    }
    out.push_str(&src[cursor..]);
    Cow::Owned(out)
}

fn decode_entities(raw: &str) -> String {
    const ENTITIES: [(&str, char); 7] = [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
        ("&apos;", '\''),
        ("&nbsp;", '\u{a0}'),
    ];
    let (mut out, mut rest) = (String::with_capacity(raw.len()), raw);
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let hit = ENTITIES.iter().find(|(name, _)| rest.starts_with(name));
        let (ch, len) = hit.map_or(('&', 1), |(name, ch)| (*ch, name.len()));
        out.push(ch);
        rest = &rest[len..];
    }
    out.push_str(rest);
    out
}

/// Returns the decoded value of attribute `wanted` from complete tag source.
fn attribute(tag_src: &str, wanted: &str) -> Option<String> {
    let body = tag_src.strip_prefix('<')?.strip_suffix('>')?;
    let mut rest = &body[name_len(body)..];
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '/'))
            .unwrap_or(rest.len());
        let name = &rest[..end];
        let Some(value) = rest[end..].trim_start().strip_prefix('=') else {
            if name.is_empty() {
                return None;
            }
            rest = &rest[end..];
            continue;
        };
        let value = value.trim_start();
        let (val, tail) = match value.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            Some(q) => value[1..].split_once(q)?,
            None => value.split_at(
                value
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(value.len()),
            ),
        };
        if name.eq_ignore_ascii_case(wanted) {
            return Some(decode_entities(val.trim()));
        }
        rest = tail;
    }
}

/// Accepts HTTP(S) addresses without embedded credentials.
fn safe_url(raw: Option<String>) -> Option<String> {
    raw.filter(|url| {
        let authority = url
            .split_once("://")
            .and_then(|(_, r)| r.split(['/', '?', '#']).next());
        is_http_url(url) && authority.is_some_and(|a| !a.contains('@'))
    })
}

/// Drops tags from `src` and decodes entities, for literal code content.
fn plain_text(src: &str) -> String {
    let (mut out, mut cursor) = (String::new(), 0);
    for tag in scan_tags(src, false) {
        out.push_str(&src[cursor..tag.pos]);
        cursor = tag.end;
    }
    out.push_str(&src[cursor..]);
    decode_entities(&out)
}

fn script_text(inner: &str, op: char) -> String {
    let text = plain_text(inner);
    let text = text.trim();
    if text.is_empty()
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-=()".contains(&b))
    {
        return text.to_owned();
    }
    let mapped = render_latex_math(&format!("{op}{{{text}}}"));
    if mapped.contains(['^', '_', '{', '\\']) {
        text.to_owned()
    } else {
        mapped
    }
}

/// Tags of one inline run keyed by byte offset, with the matching closing tag's range.
pub(crate) type InlineTags = HashMap<usize, InlineTag>;

pub(crate) struct InlineTag {
    tag: Tag,
    pair: Option<(usize, usize)>,
}

fn index_inline_tags(input: &str) -> InlineTags {
    let tags = scan_tags(input, false);
    let pairs = pair_tags(&tags);
    let spans: Vec<_> = pairs
        .iter()
        .map(|p| p.map(|i| (tags[i].pos, tags[i].end)))
        .collect();
    tags.into_iter()
        .zip(spans)
        .map(|(tag, pair)| (tag.pos, InlineTag { tag, pair }))
        .collect()
}

/// Returns the byte offset after a paired `<code>` or `<kbd>` element starting at `at`.
pub(crate) fn code_tag_end(s: &str, at: usize, idx: &mut Option<InlineTags>) -> Option<usize> {
    let InlineTag { tag, pair } = idx.get_or_insert_with(|| index_inline_tags(s)).get(&at)?;
    (tag.kind == TagKind::Open && matches!(tag.name.as_str(), "code" | "kbd")).then_some((*pair)?.1)
}

/// Maps an allowlisted tag at byte `at` into `out`, returning the bytes consumed.
///
/// Returns `None` for unknown, unmatched, or disabled tags so the caller keeps them literal.
pub(crate) fn try_inline(
    out: &mut Vec<Inline>,
    input: &str,
    at: usize,
    depth: usize,
    index: &mut Option<InlineTags>,
) -> Option<usize> {
    if !INLINE_HTML.with(Cell::get) {
        return None;
    }
    let InlineTag { tag, pair } = index
        .get_or_insert_with(|| index_inline_tags(input))
        .get(&at)?;
    let (name, tag_src) = (tag.name.as_str(), &input[tag.pos..tag.end]);
    if name == "img" && tag.kind != TagKind::Close {
        let alt = attribute(tag_src, "alt").unwrap_or_default();
        match safe_url(attribute(tag_src, "src")) {
            Some(url) => out.push(Inline::Image { alt, url }),
            None => push_text(out, &alt),
        }
        return Some(tag.end - at);
    }
    let format = matches!(name, "b" | "strong" | "i" | "em" | "s" | "del" | "strike");
    let special = matches!(name, "a" | "code" | "kbd" | "sup" | "sub");
    if !(format || special || UNWRAPPED.contains(&name)) {
        return None;
    }
    let (close_pos, close_end) = (*pair)?;
    if tag.kind == TagKind::Close {
        return Some(tag.end - at);
    }
    let inner = input.get(tag.end..close_pos)?;
    let node = match name {
        "code" | "kbd" => Inline::Code(plain_text(inner)),
        "sup" => Inline::Text(script_text(inner, '^')),
        "sub" => Inline::Text(script_text(inner, '_')),
        "a" => {
            let Some(url) = safe_url(attribute(tag_src, "href")) else {
                return Some(tag.end - at);
            };
            let label = flatten_inline_plain(&parse_inlines_depth(inner, MAX_FORMAT_DEPTH));
            let label = label.trim();
            classify_link(if label.is_empty() { &url } else { label }, &url)
        }
        _ if format && depth < MAX_FORMAT_DEPTH => {
            let nodes = parse_inlines_depth(inner, depth + 1);
            match name {
                "b" | "strong" => Inline::Bold(nodes),
                "i" | "em" => Inline::Italic(nodes),
                _ => Inline::Strikethrough(nodes),
            }
        }
        _ => return Some(tag.end - at),
    };
    match node {
        Inline::Text(text) => push_text(out, &text),
        _ if inner.trim().is_empty() => push_text(out, inner),
        node => out.push(node),
    }
    Some(close_end - at)
}

fn parse_plain(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.lines().map(|l| l.trim_end_matches('\r')).collect();
    parse_lines_depth(&lines, 0, 0)
}

/// Parses a markdown document with allowlisted raw HTML mapped to native blocks.
pub(crate) fn parse_document(input: &str) -> Vec<Block> {
    if !input.contains('<') {
        return parse_plain(input);
    }
    let clean = strip_unsafe_html(input);
    let clean = clamp_html_nesting_depth(&clean);
    let _scope = InlineHtmlScope::enter();
    parse_html_blocks(&clean, 0, 0)
}

fn heading_level(name: &str) -> Option<u8> {
    let level = name.strip_prefix('h')?.parse().ok()?;
    (name.len() == 2 && (1..=6).contains(&level)).then_some(level)
}

fn is_block_name(name: &str) -> bool {
    heading_level(name).is_some()
        || matches!(name, "details" | "hr" | "blockquote" | "ul" | "ol" | "pre")
        || matches!(name, "p" | "div" | "section" | "article" | "center")
}

fn parse_html_blocks(src: &str, depth: usize, details: usize) -> Vec<Block> {
    if depth >= MAX_BLOCK_DEPTH || !src.contains('<') {
        return parse_plain(src);
    }
    let tags = scan_tags(src, true);
    let pairs = pair_tags(&tags);
    let bytes = src.as_bytes();
    let (mut blocks, mut cursor, mut scanned) = (Vec::new(), 0, 0);
    let (mut line_start, mut line_has_non_ws) = (0, false);
    for (idx, tag) in tags.iter().enumerate() {
        if tag.pos < cursor || tag.kind == TagKind::Close || !is_block_name(&tag.name) {
            continue;
        }
        while scanned < tag.pos {
            match bytes[scanned] {
                b'\n' => (line_start, line_has_non_ws) = (scanned + 1, false),
                b if !b.is_ascii_whitespace() => line_has_non_ws = true,
                _ => {}
            }
            scanned += 1;
        }
        let indent = &src[line_start..tag.pos];
        if line_has_non_ws
            || (depth == 0 && (indent.len() > 3 || indent.bytes().any(|b| b != b' ')))
        {
            continue;
        }
        let (inner, end) = match pairs[idx] {
            _ if tag.name == "hr" => ("", tag.end),
            Some(close) => (&src[tag.end..tags[close].pos], tags[close].end),
            // An open disclosure owns the rest of the text, which keeps streaming stable.
            None if tag.name == "details" && tag.kind == TagKind::Open => {
                (&src[tag.end..], src.len())
            }
            None => continue,
        };
        blocks.extend(parse_plain(&src[cursor..tag.pos]));
        push_element(
            &mut blocks,
            tag,
            &src[tag.pos..tag.end],
            inner,
            depth,
            details,
        );
        (cursor, scanned, line_start, line_has_non_ws) = (end, end, end, false);
    }
    blocks.extend(parse_plain(&src[cursor..]));
    blocks
}

fn push_element(
    blocks: &mut Vec<Block>,
    tag: &Tag,
    tag_src: &str,
    inner: &str,
    depth: usize,
    details: usize,
) {
    let nested = |details| parse_html_blocks(inner, depth + 1, details);
    if let Some(level) = heading_level(&tag.name) {
        blocks.push(Block::Heading {
            level,
            inlines: parse_inlines(inner.trim()),
        });
        return;
    }
    match tag.name.as_str() {
        "hr" => blocks.push(Block::Rule),
        "blockquote" => blocks.push(Block::Blockquote(nested(details))),
        "pre" => blocks.push(preformatted(inner)),
        "details" => push_details(blocks, inner, depth, details),
        "ul" | "ol" => match list_items(inner, depth, details) {
            Some(items) if tag.name == "ul" => blocks.push(Block::BulletList(items)),
            Some(items) => blocks.push(Block::OrderedList {
                start: attribute(tag_src, "start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1),
                items,
            }),
            None => blocks.extend(nested(details)),
        },
        _ => blocks.extend(nested(details)),
    }
}

fn preformatted(inner: &str) -> Block {
    let tags = scan_tags(inner, false);
    let lang = tags
        .first()
        .filter(|t| t.name == "code" && t.kind == TagKind::Open)
        .and_then(|t| attribute(&inner[t.pos..t.end], "class"))
        .and_then(|class| {
            class
                .split_ascii_whitespace()
                .find_map(|c| c.strip_prefix("language-").map(str::to_owned))
        });
    let code = plain_text(inner);
    Block::CodeBlock {
        lang,
        code: code.trim_matches('\n').to_owned(),
    }
}

/// Builds list items, or `None` when text outside `<li>` would otherwise be lost.
fn list_items(inner: &str, depth: usize, details: usize) -> Option<Vec<ListItem>> {
    let tags = scan_tags(inner, true);
    let pairs = pair_tags(&tags);
    let (mut items, mut cursor) = (Vec::new(), 0);
    for (idx, tag) in tags.iter().enumerate() {
        if tag.pos < cursor {
            continue;
        }
        let close = &tags[pairs[idx]?];
        if tag.name != "li" || !inner[cursor..tag.pos].trim().is_empty() {
            return None;
        }
        cursor = close.end;
        let body = &inner[tag.end..close.pos];
        let mut children = parse_html_blocks(body, depth + 1, details);
        let inlines = match children.first_mut() {
            Some(Block::Paragraph(first)) => {
                let first = std::mem::take(first);
                children.remove(0);
                first
            }
            _ => Vec::new(),
        };
        items.push(ListItem { inlines, children });
    }
    (!items.is_empty() && inner[cursor..].trim().is_empty()).then_some(items)
}

fn push_details(blocks: &mut Vec<Block>, inner: &str, depth: usize, details: usize) {
    let tags = scan_tags(inner, true);
    let pairs = pair_tags(&tags);
    let summary = tags.first().zip(pairs.first()).and_then(|(tag, pair)| {
        let close = &tags[(*pair)?];
        (tag.name == "summary" && inner[..tag.pos].trim().is_empty())
            .then(|| (parse_inlines(inner[tag.end..close.pos].trim()), close.end))
    });
    let (summary, body_at) = summary.unwrap_or_default();
    let body = parse_html_blocks(&inner[body_at..], depth + 1, details + 1);
    if details >= MAX_DETAILS_DEPTH {
        if !summary.is_empty() {
            blocks.push(Block::Paragraph(summary));
        }
        blocks.extend(body);
        return;
    }
    let mut parts = Vec::with_capacity(body.len() + 1);
    parts.push(Block::Footnote {
        id: html_details::DETAILS_MARK.to_owned(),
        inlines: summary,
    });
    parts.extend(body);
    blocks.push(Block::Blockquote(parts));
}

#[path = "html_details.rs"]
mod html_details;
pub(crate) use html_details::{details_parts, push_synthetic_block_copy, render_details};

/// Keeps the unmounted-selection re-export compiled until `selection_cache` is wired.
const _: fn(&mut String, &Block) -> bool =
    |o, b| push_synthetic_block_copy(o, b, false, |_| String::new(), |_, _| {});

#[cfg(test)]
#[path = "raw_html_tests.rs"]
mod tests;
