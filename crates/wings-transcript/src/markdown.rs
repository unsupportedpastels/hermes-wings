//! Pure-Rust markdown block/inline parser and GPUI renderer for the transcript.
//!
//! Fenced code blocks and inline code spans never produce PR or Linear chips.

pub use crate::markdown_render::markdown_table_resize::{
    TABLE_WIDTHS_STORAGE_KEY, TableWidthsSaver, load_table_widths_json, markdown_table_key,
    serialize_table_widths, set_table_widths_saver,
};
pub use crate::markdown_render::render_blocks;
pub(crate) use crate::markdown_render::render_blocks_for_message;
use crate::{markdown_render::markdown_table as table, math::split_inline_math};
pub use table::{TableAlign, parse_table_alignments, table_alignments_for};
use wings_protocol::link_previews::{
    is_restated_linear_label, is_restated_pr_label, parse_github_pr_url, parse_linear_issue_url,
};
#[path = "markdown_ext.rs"]
pub(crate) mod ext;
pub use ext::CalloutKind;
#[path = "markdown_list.rs"]
pub(crate) mod list;
#[path = "markdown_notes.rs"]
pub(crate) mod notes;
pub use list::{ListItem, ordered_list_numbers};
use notes::parse_reply;
pub use notes::parse_room_message;
#[path = "parse_cache.rs"]
pub(crate) mod parse_cache;
pub(crate) use list::parse_for_message as parse_markdown_for_message;
pub(crate) use parse_cache::with_syntax_cache;
pub(crate) const MAX_BLOCKQUOTE_DEPTH: usize = 4;
const MAX_INLINE_DEPTH: usize = 4;

/// Top-level parsed markdown block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        inlines: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    BulletList(Vec<ListItem>),
    OrderedList {
        start: usize,
        items: Vec<ListItem>,
    },
    Blockquote(Vec<Block>),
    Callout {
        kind: CalloutKind,
        blocks: Vec<Block>,
    },
    CodeBlock {
        lang: Option<String>,
        code: String,
    },
    MathBlock(String),
    Table {
        headers: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Footnote {
        id: String,
        inlines: Vec<Inline>,
    },
    Rule,
}

/// Inline parsed markdown node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Code(String),
    Math(String),
    FootnoteRef(String),
    Link {
        label: String,
        url: String,
    },
    Image {
        alt: String,
        url: String,
    },
    GitHubPr {
        owner: String,
        repo: String,
        number: u32,
        url: String,
    },
    LinearIssue {
        workspace: String,
        identifier: String,
        url: String,
    },
    Mention {
        text: String,
        kind: crate::mention::MentionKind,
    },
}

/// Parses markdown text into a sequence of [`Block`] elements.
pub fn parse_markdown(input: &str) -> Vec<Block> {
    wings_ui::work::count(|w| {
        w.parses += 1;
        w.parsed_bytes += input.len() as u64;
    });
    crate::raw_html::parse_document(input)
}

pub(crate) fn strip_indent3(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (line.len() - trimmed.len() <= 3).then_some(trimmed)
}

pub(crate) fn parse_fence_open(line: &str) -> Option<(u8, usize, Option<String>)> {
    let trimmed = strip_indent3(line)?;
    let first = *trimmed
        .as_bytes()
        .first()
        .filter(|b| matches!(b, b'`' | b'~'))?;
    let run = trimmed.bytes().take_while(|&b| b == first).count();
    let info = (run >= 3).then(|| trimmed[run..].trim())?;
    (first != b'`' || !info.contains('`')).then(|| {
        (
            first,
            run,
            info.split_whitespace().next().map(str::to_owned),
        )
    })
}

pub(crate) fn is_fence_close(line: &str, ch: u8, open_run: usize) -> bool {
    strip_indent3(line).is_some_and(|t| {
        let run = t.bytes().take_while(|&b| b == ch).count();
        run >= open_run && t[run..].trim().is_empty()
    })
}

pub(super) fn is_rule(line: &str) -> bool {
    let mut it = line.chars().filter(|c| !c.is_whitespace());
    let Some(first) = it.next().filter(|c| matches!(c, '-' | '*' | '_')) else {
        return false;
    };
    let mut count = 1usize;
    for ch in it {
        if ch != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = strip_indent3(line)?;
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    let rest = (1..=6).contains(&hashes).then_some(&trimmed[hashes..])?;
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let c = rest.trim();
    let stripped = c.trim_end_matches('#').strip_suffix([' ', '\t']);
    Some((hashes as u8, stripped.map_or(c, str::trim_end)))
}

fn parse_bullet(line: &str) -> Option<&str> {
    list::parse_bullet_marker(line).map(|(_, text)| text)
}

fn parse_ordered(line: &str) -> Option<(usize, &str)> {
    list::parse_ordered_marker(line).map(|(start, _, text)| (start, text))
}

pub(crate) fn list_marker_col(line: &str) -> Option<usize> {
    list::parse_bullet_marker(line)
        .filter(|_| !is_rule(line))
        .map(|(col, _)| col)
        .or_else(|| list::parse_ordered_marker(line).map(|(_, col, _)| col))
}

fn is_blockquote(line: &str) -> bool {
    strip_indent3(line).is_some_and(|t| t.starts_with('>'))
}

fn strip_blockquote_prefix(line: &str) -> &str {
    let trimmed = line.trim_start_matches(' ');
    let rest = trimmed.strip_prefix('>').unwrap_or(trimmed);
    rest.strip_prefix(' ').unwrap_or(rest)
}

fn find_backtick_close(bytes: &[u8], pos: usize, ticks: &mut Option<Vec<usize>>) -> Option<usize> {
    let next = *ticks
        .get_or_insert_with(|| notes::build_backtick_table(bytes))
        .get(pos)?;
    (next != usize::MAX).then_some(next)
}

fn has_even_trailing_backslashes(s: &str) -> bool {
    s.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0
}

pub(crate) fn split_table_cells(line: &str) -> Vec<&str> {
    let inner = line.trim();
    let inner = inner.strip_prefix('|').unwrap_or(inner);
    let inner = inner
        .strip_suffix('|')
        .filter(|s| has_even_trailing_backslashes(s))
        .unwrap_or(inner);
    let bytes = inner.as_bytes();
    let (mut out, mut start, mut i, mut ticks) = (Vec::new(), 0, 0, None);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'`' => {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                i = find_backtick_close(bytes, i, &mut ticks).map_or(i + run, |e| e + run);
            }
            b'|' => {
                out.push(inner[start..i].trim());
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push(inner[start..].trim());
    out
}

fn is_table_delimiter(line: &str) -> bool {
    table::is_table_delimiter(line)
}

fn ends_unescaped_ddollar(s: &str) -> Option<&str> {
    s.strip_suffix("$$")
        .filter(|before| has_even_trailing_backslashes(before))
}

fn starts_display_math(trimmed: &str) -> bool {
    trimmed == "$$"
        || trimmed
            .strip_prefix("$$")
            .and_then(ends_unescaped_ddollar)
            .is_some_and(|inner| !inner.trim().is_empty())
}

pub(super) fn starts_table(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    line.contains('|') && lines.get(idx + 1).is_some_and(|n| is_table_delimiter(n))
}

pub(super) fn starts_block(lines: &[&str], idx: usize) -> bool {
    starts_non_table_block(lines, idx) || starts_table(lines, idx)
}

pub(super) fn starts_non_table_block(lines: &[&str], idx: usize) -> bool {
    let line = lines[idx];
    let trimmed = line.trim();
    trimmed.is_empty()
        || parse_fence_open(line).is_some()
        || starts_display_math(trimmed)
        || is_rule(line)
        || parse_heading(line).is_some()
        || is_blockquote(line)
        || parse_bullet(line).is_some()
        || parse_ordered(line).is_some()
        || ext::parse_footnote_def(line).is_some()
}

pub(crate) fn parse_lines_depth(lines: &[&str], depth: usize, list_depth: usize) -> Vec<Block> {
    let (mut blocks, mut i) = (Vec::new(), 0);
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if depth + list_depth == 0 {
            crate::growing::note_start(line);
        }
        if let Some((fc, run, lang)) = parse_fence_open(line) {
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && !is_fence_close(lines[i], fc, run) {
                body.push(lines[i]);
                i += 1;
            }
            let closed = i < lines.len();
            i += usize::from(closed);
            let code = body.join("\n");
            crate::mermaid::record_fence_closed(lang.as_deref(), &code, closed);
            blocks.push(Block::CodeBlock { lang, code });
            continue;
        }

        if let Some(after) = trimmed.strip_prefix("$$") {
            if let Some(inner) = ends_unescaped_ddollar(after)
                && !inner.trim().is_empty()
            {
                blocks.push(Block::MathBlock(inner.trim().to_owned()));
                i += 1;
                continue;
            }
            if after.trim().is_empty() {
                i += 1;
                let mut body = Vec::new();
                while i < lines.len() {
                    if let Some(before) = ends_unescaped_ddollar(lines[i].trim()) {
                        if !before.trim().is_empty() {
                            body.push(before.trim_end());
                        }
                        i += 1;
                        break;
                    }
                    body.push(lines[i]);
                    i += 1;
                }
                blocks.push(Block::MathBlock(body.join("\n").trim().to_owned()));
                continue;
            }
        }

        if is_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }

        if let Some((level, content)) = parse_heading(line) {
            blocks.push(Block::Heading {
                level,
                inlines: parse_inlines(content),
            });
            i += 1;
            continue;
        }

        if is_blockquote(line) {
            let mut quoted = Vec::new();
            while i < lines.len() && is_blockquote(lines[i]) {
                quoted.push(strip_blockquote_prefix(lines[i]));
                i += 1;
            }
            blocks.push(ext::build_blockquote(&quoted, depth, |body, next| {
                parse_lines_depth(body, next, list_depth)
            }));
            continue;
        }

        if line.contains('|')
            && let Some(alignments) = lines.get(i + 1).and_then(|n| parse_table_alignments(n))
        {
            let headers: Vec<Vec<Inline>> = split_table_cells(line)
                .into_iter()
                .map(parse_inlines)
                .collect();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_line = lines[i];
                if row_line.trim().is_empty()
                    || !row_line.contains('|')
                    || parse_fence_open(row_line).is_some()
                    || parse_heading(row_line).is_some()
                    || is_blockquote(row_line)
                {
                    break;
                }
                rows.push(
                    split_table_cells(row_line)
                        .into_iter()
                        .map(parse_inlines)
                        .collect(),
                );
                i += 1;
            }
            table::record_alignments(&headers, &rows, alignments);
            blocks.push(Block::Table { headers, rows });
            continue;
        }

        if parse_bullet(line).is_some() {
            let items = list::collect_list_items(lines, &mut i, false, depth, list_depth);
            blocks.push(Block::BulletList(items));
            continue;
        }

        if let Some((start, _)) = parse_ordered(line) {
            let items = list::collect_list_items(lines, &mut i, true, depth, list_depth);
            blocks.push(Block::OrderedList { start, items });
            continue;
        }

        if let Some(footnote) = ext::parse_footnote_block(lines, &mut i) {
            blocks.push(footnote);
            continue;
        }

        let mut para = vec![trimmed];
        i += 1;
        while i < lines.len() && !starts_block(lines, i) {
            para.push(lines[i].trim());
            i += 1;
        }
        crate::directives::push_paragraph(&mut blocks, &para.join("\n"));
    }

    blocks
}

/// Parses inline markdown formatting, inline code, inline math, and links.
pub fn parse_inlines(input: &str) -> Vec<Inline> {
    parse_inlines_depth(input, 0)
}

pub(crate) fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text(prev)) = out.last_mut() {
        prev.push_str(text);
    } else {
        out.push(Inline::Text(text.to_owned()));
    }
}

fn push_char(out: &mut Vec<Inline>, ch: char) {
    let mut buf = [0u8; 4];
    push_text(out, ch.encode_utf8(&mut buf));
}

pub(crate) fn classify_link(label: &str, url: &str) -> Inline {
    if let Some(pr) = parse_github_pr_url(url)
        && is_restated_pr_label(label, &pr)
    {
        return Inline::GitHubPr {
            owner: pr.owner,
            repo: pr.repo,
            number: pr.number,
            url: url.to_owned(),
        };
    }
    if let Some(issue) = parse_linear_issue_url(url)
        && is_restated_linear_label(label, &issue)
    {
        return Inline::LinearIssue {
            workspace: issue.workspace,
            identifier: issue.identifier,
            url: url.to_owned(),
        };
    }
    Inline::Link {
        label: label.to_owned(),
        url: url.to_owned(),
    }
}

fn count_byte(s: &str, target: u8) -> usize {
    s.bytes().filter(|&b| b == target).count()
}

fn trim_trailing_url_punct(mut raw: &str) -> &str {
    let (open_p, mut close_p) = (count_byte(raw, b'('), count_byte(raw, b')'));
    let (open_b, mut close_b) = (count_byte(raw, b'['), count_byte(raw, b']'));
    while let Some(last) = raw.chars().last() {
        if last == ')' && close_p > open_p {
            close_p -= 1;
        } else if last == ']' && close_b > open_b {
            close_b -= 1;
        } else if !matches!(
            last,
            ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\'' | '`' | '>'
        ) {
            break;
        }
        raw = &raw[..raw.len() - last.len_utf8()];
    }
    raw
}

fn build_match_table(bytes: &[u8], open: u8, close: u8, allow_newlines: bool) -> Vec<usize> {
    let (mut out, mut stack, mut i) = (vec![usize::MAX; bytes.len()], Vec::new(), 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !allow_newlines && matches!(b, b'\n' | b'\r') {
            stack.clear();
        } else if b == open {
            stack.push(i);
        } else if b == close
            && let Some(start) = stack.pop()
        {
            out[start] = i;
        }
        i += 1;
    }
    out
}

type ParensTable = (Vec<usize>, Vec<usize>);

fn build_parens_table(input: &str) -> ParensTable {
    let mut ws = vec![0usize; input.len() + 1];
    let mut count = 0;
    for (idx, ch) in input.char_indices() {
        count += usize::from(ch.is_whitespace());
        ws[idx + ch.len_utf8()] = count;
    }
    (build_match_table(input.as_bytes(), b'(', b')', false), ws)
}

fn parse_markdown_link<'a>(
    input: &'a str,
    pos: usize,
    brackets: &mut Option<Vec<usize>>,
    parens: &mut Option<ParensTable>,
) -> Option<(&'a str, &'a str, usize)> {
    let bytes = input.as_bytes();
    let close_b = *brackets
        .get_or_insert_with(|| build_match_table(bytes, b'[', b']', true))
        .get(pos)?;
    if close_b == usize::MAX || bytes.get(close_b + 1) != Some(&b'(') {
        return None;
    }
    let (p_table, ws) = parens.get_or_insert_with(|| build_parens_table(input));
    let close_p = *p_table.get(close_b + 1)?;
    if close_p == usize::MAX {
        return None;
    }
    let raw = &input[close_b + 2..close_p];
    let lead = raw.len() - raw.trim_start().len();
    let url = raw[lead..].trim_end();
    let url_start = close_b + 2 + lead;
    if url.is_empty() || ws[url_start + url.len()] != ws[url_start] {
        return None;
    }
    Some((&input[pos + 1..close_b], url, close_p + 1 - pos))
}

fn find_unescaped_ddollar(s: &str) -> Option<usize> {
    let (bytes, mut j) = (s.as_bytes(), 0);
    while j + 1 < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'$' if bytes[j + 1] == b'$' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

fn is_currency_math_collision(expr: &str, tail: &str) -> bool {
    if tail.starts_with('$') {
        return true;
    }
    if !expr.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    // markdown-preprocess.ts:949-978: keep currency ranges/prefixes like `$100-$x$` literal.
    if expr.ends_with([
        '+', '-', '*', '/', '=', '<', '>', '^', '_', ',', ';', ':', '(',
    ]) {
        return true;
    }
    let next_is_word = tail
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '\\');
    next_is_word && !expr.contains(['\\', '+', '*', '/', '=', '<', '>', '^', '_', '{', '}'])
}

pub(crate) fn parse_inlines_depth(input: &str, depth: usize) -> Vec<Inline> {
    let (mut out, bytes) = (Vec::new(), input.as_bytes());
    let (mut brackets, mut parens, mut ticks, mut html) = (None, None, None, None);
    let (mut no_gt, mut no_comment, mut no_ddollar, mut no_delim, mut i) =
        (false, false, false, [false; 5], 0);

    while i < bytes.len() {
        let rest = &input[i..];
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                let next = bytes[i + 1];
                if b"\\*_`$[]()#~!|<>\n".contains(&next) {
                    push_char(&mut out, next as char);
                    i += 2;
                } else {
                    push_char(&mut out, '\\');
                    i += 1;
                }
            }
            b'`' => {
                let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                if let Some(end) = find_backtick_close(bytes, i, &mut ticks) {
                    let norm = input[i + run..end].replace('\n', " ");
                    let mut code = norm.as_str();
                    if code.len() >= 2
                        && code.starts_with(' ')
                        && code.ends_with(' ')
                        && code.bytes().any(|b| b != b' ')
                    {
                        code = &code[1..code.len() - 1];
                    }
                    out.push(Inline::Code(code.to_owned()));
                    i = end + run;
                } else {
                    push_text(&mut out, &input[i..i + run]);
                    i += run;
                }
            }
            b'$' => {
                if let Some(after) = rest.strip_prefix("$$") {
                    if !no_ddollar {
                        if let Some(end) = find_unescaped_ddollar(after) {
                            let inner = &after[..end];
                            if !inner.trim().is_empty() && !inner.contains('\n') {
                                out.push(Inline::Math(inner.trim().to_owned()));
                                i += 2 + end + 2;
                                continue;
                            }
                        } else {
                            no_ddollar = true;
                        }
                    }
                    push_text(&mut out, "$$");
                    i += 2;
                } else if let Some((expr, tail)) = split_inline_math(rest)
                    && !is_currency_math_collision(expr, tail)
                {
                    out.push(Inline::Math(expr.to_owned()));
                    i += 1 + expr.len() + 1;
                } else {
                    push_char(&mut out, '$');
                    i += 1;
                }
            }
            b'!' if bytes.get(i + 1) == Some(&b'[') => {
                if let Some((alt, url, consumed)) =
                    parse_markdown_link(input, i + 1, &mut brackets, &mut parens)
                {
                    if ext::is_safe_image_url(url) {
                        out.push(Inline::Image {
                            alt: alt.to_owned(),
                            url: url.to_owned(),
                        });
                    } else {
                        push_text(&mut out, &input[i..i + 1 + consumed]);
                    }
                    i += 1 + consumed;
                } else {
                    push_char(&mut out, '!');
                    i += 1;
                }
            }
            b'[' => {
                if let Some((label, url, consumed)) =
                    parse_markdown_link(input, i, &mut brackets, &mut parens)
                {
                    out.push(classify_link(label, url));
                    i += consumed;
                } else if let Some((id, consumed)) = ext::parse_footnote_ref(input, i) {
                    out.push(Inline::FootnoteRef(id.to_owned()));
                    i += consumed;
                } else {
                    push_char(&mut out, '[');
                    i += 1;
                }
            }
            b'<' => {
                if rest.starts_with("<https://") || rest.starts_with("<http://") {
                    if !no_gt {
                        match rest[1..]
                            .char_indices()
                            .find(|&(_, c)| c == '>' || c == '<' || c.is_whitespace())
                        {
                            Some((rel_end, '>')) => {
                                let url = &rest[1..1 + rel_end];
                                out.push(classify_link(url, url));
                                i += rel_end + 2;
                                continue;
                            }
                            Some(_) => {}
                            None => no_gt = true,
                        }
                    }
                } else if let Some(consumed) =
                    crate::raw_html::try_inline(&mut out, input, i, depth, &mut html)
                {
                    i += consumed;
                    continue;
                } else if let Some((is_br, consumed)) =
                    ext::parse_raw_html_token(rest, &mut no_gt, &mut no_comment)
                {
                    if is_br {
                        push_char(&mut out, '\n');
                    } else {
                        push_text(&mut out, &rest[..consumed]);
                    }
                    i += consumed;
                    continue;
                }
                push_char(&mut out, '<');
                i += 1;
            }
            b'h' if rest.starts_with("https://") || rest.starts_with("http://") => {
                let mut end = if rest.starts_with("https://") { 8 } else { 7 };
                let rbytes = rest.as_bytes();
                while end < rbytes.len()
                    && !rbytes[end].is_ascii_whitespace()
                    && !matches!(rbytes[end], b'<' | b'>' | b'"' | b'\'' | b'`' | b'*')
                {
                    end += 1;
                }
                let cand = trim_trailing_url_punct(&rest[..end]);
                if cand.len() > 8 {
                    out.push(classify_link(cand, cand));
                    i += cand.len();
                } else {
                    push_char(&mut out, 'h');
                    i += 1;
                }
            }
            b'*' | b'_' if depth < MAX_INLINE_DEPTH => {
                let ch = bytes[i];
                let prev_is_alnum = input[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
                if ch == b'_' && prev_is_alnum {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'_').count();
                    push_text(&mut out, &input[i..i + run]);
                    i += run;
                    continue;
                }
                let double = i + 1 < bytes.len() && bytes[i + 1] == ch;
                let (slot, delim, step) = match (ch, double) {
                    (b'*', true) => (1, "**", 2),
                    (b'*', false) => (0, "*", 1),
                    (_, true) => (3, "__", 2),
                    _ => (2, "_", 1),
                };
                if !no_delim[slot] {
                    let inner_rest = &input[i + step..];
                    if !inner_rest.starts_with(char::is_whitespace) {
                        if let Some(end) =
                            ext::find_delim_close(input, i + step, delim, ch == b'_', &mut ticks)
                        {
                            let nodes = parse_inlines_depth(&inner_rest[..end], depth + 1);
                            out.push(if double {
                                Inline::Bold(nodes)
                            } else {
                                Inline::Italic(nodes)
                            });
                            i += step + end + step;
                            continue;
                        }
                        no_delim[slot] = true;
                    }
                }
                push_char(&mut out, ch as char);
                i += 1;
            }
            b'~' => {
                if let Some((node, consumed)) =
                    ext::try_parse_strike(input, i, depth, &mut no_delim[4], &mut ticks)
                {
                    out.push(node);
                    i += consumed;
                } else {
                    let run = bytes[i..].iter().take_while(|&&b| b == b'~').count();
                    push_text(&mut out, &input[i..i + run]);
                    i += run;
                }
            }
            _ => {
                // This byte is already known to be literal. Keep the rest of
                // the prose together until a possible inline opener. All such
                // openers are ASCII, so both ends are UTF-8 boundaries.
                let start = i;
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' | b'`' | b'$' | b'!' | b'[' | b'<' | b'*' | b'_' | b'~' => break,
                        b'h' if bytes[i..].starts_with(b"http") => break,
                        _ => i += 1,
                    }
                }
                push_text(&mut out, &input[start..i]);
            }
        }
    }

    out
}
