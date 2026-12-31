//! Compact, zero-dependency, UTF-8-safe syntax highlighter for fenced code blocks.
//!
//! Emits strictly sorted, non-overlapping byte-range [`HighlightStyle`] spans using
//! semantic [`Theme`] colors (zero hardcoded hex/RGB literals).

use std::ops::Range;
use std::sync::Arc;
use wings_ui::scale::chat_px;

#[cfg(test)]
use gpui::{AnyElement, IntoElement, StyledText};
use gpui::{HighlightStyle, Hsla, SharedString};
use wings_tokens::code_colors;
use wings_ui::Theme;

use crate::markdown::parse_cache::{
    self, JS_KW, JS_TY, PY_KW, PY_TY, RUST_KW, RUST_TY, SH_KW, SQL_KW, SQL_TY,
};

#[path = "syntax_markdown.rs"]
pub(crate) mod markdown;
#[path = "syntax_markup.rs"]
mod markup;
#[path = "syntax_ops.rs"]
mod ops;
#[path = "syntax_params.rs"]
mod params;

/// Single styled byte span covering a non-empty UTF-8 slice of a code buffer.
pub type HighlightSpan = (Range<usize>, HighlightStyle);

/// Single theme-independent token span covering a non-empty UTF-8 slice of a code buffer.
pub(crate) type TokenSpan = (Range<usize>, TokenKind);

/// Supported fenced-code highlighting language after tag normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Lang {
    Rust,
    Js,
    Python,
    Shell,
    Json,
    Toml,
    Yaml,
    Sql,
    Diff,
    Markup,
    Markdown,
}

/// Theme-independent lexical token category mapped to a [`HighlightStyle`] on read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Comment,
    String,
    Keyword,
    Type,
    Primitive,
    Number,
    Function,
    Attribute,
    Constant,
    Key,
    Deleted,
    Heading,
    Strong,
    Emphasis,
    LinkText,
}

impl Lang {
    const fn has_slash_comments(self) -> bool {
        matches!(self, Self::Rust | Self::Js | Self::Json)
    }

    const fn has_hash_comments(self) -> bool {
        matches!(self, Self::Python | Self::Shell | Self::Toml | Self::Yaml)
    }

    const fn has_triple_quotes(self) -> bool {
        matches!(self, Self::Python | Self::Toml)
    }

    const fn has_backticks(self) -> bool {
        matches!(self, Self::Js | Self::Shell)
    }

    fn is_keyword(self, word: &str) -> bool {
        match self {
            Self::Rust => RUST_KW.binary_search(&word).is_ok(),
            Self::Js => JS_KW.binary_search(&word).is_ok(),
            Self::Python => PY_KW.binary_search(&word).is_ok(),
            Self::Shell => SH_KW.binary_search(&word).is_ok(),
            Self::Json => matches!(word, "true" | "false" | "null"),
            Self::Toml => matches!(word, "true" | "false"),
            Self::Yaml => matches!(word, "true" | "false" | "null" | "yes" | "no"),
            Self::Sql => contains_ascii_ci(SQL_KW, word),
            Self::Diff | Self::Markup | Self::Markdown => false,
        }
    }

    fn is_primitive_type(self, word: &str) -> bool {
        match self {
            Self::Rust => RUST_TY.binary_search(&word).is_ok(),
            Self::Js => JS_TY.binary_search(&word).is_ok(),
            Self::Python => PY_TY.binary_search(&word).is_ok(),
            Self::Sql => contains_ascii_ci(SQL_TY, word),
            _ => false,
        }
    }

    fn is_type(self, word: &str) -> bool {
        match self {
            Self::Rust | Self::Js | Self::Python => starts_ascii_upper(word),
            _ => false,
        }
    }

    fn introduces_fn(self, word: &str) -> bool {
        matches!(
            (self, word),
            (Self::Rust, "fn") | (Self::Js, "function") | (Self::Python, "def")
        )
    }
}

fn contains_ascii_ci(sorted_lower: &[&str], word: &str) -> bool {
    sorted_lower
        .binary_search_by(|kw| kw.bytes().cmp(word.bytes().map(|b| b.to_ascii_lowercase())))
        .is_ok()
}

/// How `kind` is drawn. Desktop keeps one light and one dark palette for code in every theme
/// (`components/chat/shiki-config.ts`).
pub(crate) fn style_for(kind: TokenKind, theme: &Theme) -> HighlightStyle {
    if let Some(style) = markdown::style(kind, theme) {
        return style;
    }
    let pair = match kind {
        TokenKind::Comment => code_colors::COMMENT,
        TokenKind::Heading | TokenKind::Strong | TokenKind::Emphasis | TokenKind::LinkText => {
            code_colors::INK
        }
        TokenKind::String => code_colors::STRING,
        TokenKind::Keyword => code_colors::KEYWORD,
        TokenKind::Type => code_colors::TYPE,
        TokenKind::Key => code_colors::KEY,
        TokenKind::Deleted => code_colors::DELETED,
        TokenKind::Function => code_colors::FUNCTION,
        TokenKind::Primitive | TokenKind::Number | TokenKind::Attribute | TokenKind::Constant => {
            code_colors::CONSTANT
        }
    };
    HighlightStyle {
        color: Some(theme.color(pair)),
        ..HighlightStyle::default()
    }
}

/// Ink of the code between the tokens of a language that is known.
pub(crate) fn code_ink(theme: &Theme) -> Hsla {
    theme.color(code_colors::INK)
}

/// Returns cached, sorted, non-overlapping, theme-independent token spans for `code` under
/// `lang`, or a shared empty slice when `lang` is unrecognized.
pub(crate) fn tokenize_code(code: &str, lang: &str) -> Arc<[TokenSpan]> {
    let Some(lang) = Lang::from_tag(lang).filter(|_| !parse_cache::is_huge_code(code)) else {
        return parse_cache::empty_tokens();
    };
    parse_cache::get_or_insert_syntax_tokens(lang, code, || scan_tokens(code, lang))
}

pub(crate) fn scan_tokens(code: &str, lang: Lang) -> Vec<TokenSpan> {
    match lang {
        Lang::Diff => return markup::scan_diff(code),
        Lang::Markup => return markup::scan_markup(code),
        Lang::Markdown => return markdown::scan_markdown(code),
        _ => {}
    }
    let (bytes, len) = (code.as_bytes(), code.len());
    let (mut out, mut i, mut line_start, mut expect_fn) = (Vec::new(), 0, true, false);
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            (i, line_start) = (i + 1, true);
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        if b >= 0x80 {
            (i, line_start, expect_fn) = (i + char_len(code, i), false, false);
            continue;
        }
        let (start, at_start) = (i, line_start);
        line_start = false;
        let (end, kind) = scan_token(code, start, lang, at_start, expect_fn);
        if let Some(k) = kind
            && end > start
        {
            out.push((start..end, k));
            expect_fn = k == TokenKind::Keyword && lang.introduces_fn(&code[start..end]);
        } else {
            expect_fn = false;
        }
        i = end.max(start + 1);
    }
    if lang == Lang::Shell {
        return params::mark_shell(code, &out);
    }
    params::mark_params(code, lang, &mut out);
    out
}

/// True when code tagged `tag` is drawn in syntax colors.
pub(crate) fn is_known_language(tag: &str) -> bool {
    Lang::from_tag(tag).is_some()
}

/// Returns sorted, non-overlapping highlight spans for `code` under `lang`, or an empty
/// vector when `lang` is unrecognized.
#[cfg(test)]
pub(crate) fn highlight_code(code: &str, lang: &str, theme: &Theme) -> Vec<HighlightSpan> {
    tokenize_code(code, lang)
        .iter()
        .map(|(range, kind)| (range.clone(), style_for(*kind, theme)))
        .collect()
}

/// Single owned source line paired with its relative highlight spans.
pub(crate) type HighlightedLineData = (SharedString, Vec<(Range<usize>, HighlightStyle)>);

/// Splits cached token spans across `\n`-delimited lines, returning owned text plus highlight spans.
pub(crate) fn highlight_lines_data(
    code: &str,
    lang: Option<&str>,
    theme: &Theme,
) -> Vec<HighlightedLineData> {
    let Some(tokens) = lang
        .map(|tag| tokenize_code(code, tag))
        .filter(|t| !t.is_empty())
    else {
        return code
            .split('\n')
            .map(|line| (SharedString::from(line.to_owned()), Vec::new()))
            .collect();
    };
    slice_line_mapped(code, &tokens, |kind| style_for(kind, theme))
        .into_iter()
        .map(|(line, line_spans)| (SharedString::from(line.to_owned()), line_spans))
        .collect()
}

/// Builds per-line selectable fenced code rows matching `markdown_render::build_code_lines`.
pub(crate) fn build_selectable_code_lines(lang: Option<&str>, code: &str, t: &Theme) -> gpui::Div {
    use crate::selection::{BlockKind, with_block_kind};
    use crate::selection_text::{selectable_plain, selectable_styled};
    use gpui::prelude::FluentBuilder;
    use gpui::{InteractiveElement, ParentElement, Styled, StyledText, div};
    let known = lang.is_some_and(is_known_language);
    let mut inner = div()
        .flex_none()
        .when(known, |el| el.text_color(code_ink(t)));
    for (text, spans) in highlight_lines_data(code, lang, t) {
        let child = with_block_kind(BlockKind::CodeLine, || {
            if spans.is_empty() {
                selectable_plain(text)
            } else {
                selectable_styled(StyledText::new(text.clone()).with_highlights(spans), text)
            }
        });
        inner = inner.child(
            div()
                .min_h(chat_px(crate::markdown_render::CODE_LINE_HEIGHT_PX))
                .whitespace_nowrap()
                .child(child),
        );
    }
    inner.debug_selector(|| "transcript-code-content".to_owned())
}

/// Splits cached token spans across `\n`-delimited lines and maps [`TokenKind`] to
/// `theme` styles on read, emitting a [`StyledText`] only for styled lines.
#[cfg(test)]
pub(crate) fn highlight_lines(code: &str, lang: Option<&str>, theme: &Theme) -> Vec<AnyElement> {
    highlight_lines_data(code, lang, theme)
        .into_iter()
        .map(|(text, line_spans)| {
            if line_spans.is_empty() {
                text.into_any_element()
            } else {
                StyledText::new(text)
                    .with_highlights(line_spans)
                    .into_any_element()
            }
        })
        .collect()
}

type LineSpans<'a, U> = (&'a str, Vec<(Range<usize>, U)>);

#[cfg(test)]
pub(crate) fn slice_line_spans<'a>(
    code: &'a str,
    spans: &[HighlightSpan],
) -> Vec<LineSpans<'a, HighlightStyle>> {
    slice_line_mapped(code, spans, std::convert::identity)
}

fn slice_line_mapped<'a, T: Copy, U>(
    code: &'a str,
    spans: &[(Range<usize>, T)],
    map: impl Fn(T) -> U,
) -> Vec<LineSpans<'a, U>> {
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut cursor = 0;
    for line in code.split('\n') {
        let end = offset + line.len();
        while cursor < spans.len() && spans[cursor].0.end <= offset {
            cursor += 1;
        }
        let mut line_spans = Vec::new();
        let mut idx = cursor;
        while idx < spans.len() && spans[idx].0.start < end {
            let s = spans[idx].0.start.max(offset) - offset;
            let e = spans[idx].0.end.min(end) - offset;
            if s < e {
                line_spans.push((s..e, map(spans[idx].1)));
            }
            if spans[idx].0.end <= end {
                cursor = idx + 1;
            }
            idx += 1;
        }
        lines.push((line, line_spans));
        offset = end.saturating_add(1);
    }
    lines
}

fn scan_token(
    code: &str,
    i: usize,
    lang: Lang,
    line_start: bool,
    expect_fn: bool,
) -> (usize, Option<TokenKind>) {
    let bytes = code.as_bytes();
    let (b, next) = (bytes[i], bytes.get(i + 1).copied());
    let hit = |end, kind| (end, Some(kind));
    if lang.has_slash_comments() && b == b'/' && next == Some(b'/') {
        return hit(scan_to_eol(bytes, i + 2), TokenKind::Comment);
    }
    if (lang.has_slash_comments() || lang == Lang::Sql) && b == b'/' && next == Some(b'*') {
        return hit(
            scan_block_comment(bytes, i + 2, lang == Lang::Rust),
            TokenKind::Comment,
        );
    }
    if lang == Lang::Sql && b == b'-' && next == Some(b'-') {
        return hit(scan_to_eol(bytes, i + 2), TokenKind::Comment);
    }
    if lang.has_hash_comments() && b == b'#' {
        return hit(scan_to_eol(bytes, i + 1), TokenKind::Comment);
    }
    if lang == Lang::Rust && b == b'#' {
        let br = if next == Some(b'!') { i + 2 } else { i + 1 };
        if bytes.get(br) == Some(&b'[') {
            return hit(scan_bracket_attr(code, br + 1), TokenKind::Attribute);
        }
    }
    if lang == Lang::Toml && line_start && b == b'[' {
        return (scan_toml_header(bytes, i), None);
    }
    if matches!(lang, Lang::Python | Lang::Js) && b == b'@' && next.is_some_and(is_ident_start) {
        return hit(scan_ident(bytes, i + 1), TokenKind::Attribute);
    }
    if lang == Lang::Shell && b == b'$' {
        return scan_shell_var(bytes, i).map_or((i + 1, None), |e| hit(e, TokenKind::Function));
    }
    if lang == Lang::Rust
        && let Some(end) = scan_rust_prefixed_string(code, i)
    {
        return hit(end, TokenKind::String);
    }
    if lang == Lang::Python
        && let Some(end) = scan_py_prefixed_string(code, i)
    {
        return hit(end, TokenKind::String);
    }
    if lang.has_triple_quotes() && matches!(b, b'"' | b'\'') && is_triple(bytes, i, b) {
        let esc = !(lang == Lang::Toml && b == b'\'');
        return hit(scan_delimited(code, i + 3, b, true, esc), TokenKind::String);
    }
    if b == b'"' {
        let end = scan_delimited(code, i + 1, b'"', false, true);
        let is_key = lang == Lang::Json && followed_by_byte(bytes, end, b':');
        return hit(
            end,
            if is_key {
                TokenKind::Key
            } else {
                TokenKind::String
            },
        );
    }
    if b == b'\'' {
        return scan_single_quote(code, i, lang);
    }
    if lang.has_backticks() && b == b'`' {
        return hit(
            scan_delimited(code, i + 1, b'`', false, true),
            TokenKind::String,
        );
    }
    if b.is_ascii_digit()
        || (lang == Lang::Json && b == b'-' && next.is_some_and(|c| c.is_ascii_digit()))
    {
        return hit(scan_number(bytes, i, lang), TokenKind::Number);
    }
    if is_ident_start(b) {
        return scan_word(code, i, lang, expect_fn);
    }
    if lang == Lang::Yaml && b == b'~' {
        return hit(i + 1, TokenKind::Constant);
    }
    match ops::operator_end(bytes, i, lang) {
        Some(end) => hit(end, TokenKind::Keyword),
        None => (i + 1, None),
    }
}

fn scan_word(code: &str, i: usize, lang: Lang, expect_fn: bool) -> (usize, Option<TokenKind>) {
    let bytes = code.as_bytes();
    let mut end = scan_ident(bytes, i);
    if matches!(lang, Lang::Toml | Lang::Yaml) {
        while bytes.get(end) == Some(&b'-') && bytes.get(end + 1).is_some_and(is_ident_cont) {
            end = scan_ident(bytes, end + 1);
        }
    }
    let word = &code[i..end];
    if lang == Lang::Toml && followed_by_byte(bytes, end, b'=') {
        return (end, None);
    }
    if lang == Lang::Yaml && followed_by_yaml_colon(bytes, end) {
        return (end, None);
    }
    if ops::is_constant(lang, word) {
        return (end, Some(TokenKind::Constant));
    }
    if lang.is_keyword(word) {
        return (end, Some(TokenKind::Keyword));
    }
    if lang.is_primitive_type(word) {
        return (end, Some(TokenKind::Primitive));
    }
    if lang == Lang::Rust && bytes.get(end) == Some(&b'!') && bytes.get(end + 1) != Some(&b'=') {
        return (end + 1, Some(TokenKind::Function));
    }
    let has_calls = matches!(lang, Lang::Rust | Lang::Js | Lang::Python);
    if has_calls && (expect_fn || bytes.get(end) == Some(&b'(')) {
        return (end, Some(TokenKind::Function));
    }
    if lang.is_type(word) {
        return (end, Some(TokenKind::Type));
    }
    let is_turbofish = lang == Lang::Rust && bytes.get(end..end + 3) == Some(b"::<");
    (end, is_turbofish.then_some(TokenKind::Function))
}

fn scan_single_quote(code: &str, i: usize, lang: Lang) -> (usize, Option<TokenKind>) {
    let bytes = code.as_bytes();
    if lang == Lang::Rust {
        if let Some(end) = scan_rust_char(code, i) {
            return (end, Some(TokenKind::String));
        }
        if bytes.get(i + 1).copied().is_some_and(is_ident_start) {
            return (scan_ident(bytes, i + 1), Some(TokenKind::Attribute));
        }
        return (i + 1, None);
    }
    if lang == Lang::Sql {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\'' {
                if bytes.get(j + 1) == Some(&b'\'') {
                    j += 2;
                    continue;
                }
                return (j + 1, Some(TokenKind::String));
            }
            j += step(code, j);
        }
        return (bytes.len(), Some(TokenKind::String));
    }
    let esc = !matches!(lang, Lang::Shell | Lang::Toml);
    (
        scan_delimited(code, i + 1, b'\'', false, esc),
        Some(TokenKind::String),
    )
}

fn scan_rust_char(code: &str, i: usize) -> Option<usize> {
    let (bytes, j) = (code.as_bytes(), i + 1);
    let first = *bytes.get(j)?;
    if matches!(first, b'\'' | b'\n' | b'\r') {
        return None;
    }
    let next = if first == b'\\' {
        let k = j + 1;
        let esc = *bytes.get(k)?;
        if esc == b'u' && bytes.get(k + 1) == Some(&b'{') {
            let end = scan_while(bytes, k + 2, |c| c.is_ascii_hexdigit() || c == b'_');
            (bytes.get(end) == Some(&b'}')).then_some(end + 1)?
        } else if esc == b'x' {
            let ok = bytes.get(k + 1).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(k + 2).is_some_and(u8::is_ascii_hexdigit);
            ok.then_some(k + 3)?
        } else {
            k + step(code, k)
        }
    } else {
        j + step(code, j)
    };
    (bytes.get(next) == Some(&b'\'')).then_some(next + 1)
}

fn scan_rust_prefixed_string(code: &str, i: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let b = bytes[i];
    if matches!(b, b'b' | b'c') {
        let cur = *bytes.get(i + 1)?;
        if cur == b'"' {
            return Some(scan_delimited(code, i + 2, b'"', false, true));
        }
        if b == b'b' && cur == b'\'' {
            return scan_rust_char(code, i + 1);
        }
    }
    scan_rust_raw_string(code, i)
}

fn scan_rust_raw_string(code: &str, i: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let pos = if matches!(bytes.get(i), Some(b'b' | b'c')) {
        i + 1
    } else {
        i
    };
    if bytes.get(pos) != Some(&b'r') {
        return None;
    }
    let q = scan_while(bytes, pos + 1, |c| c == b'#');
    if bytes.get(q) != Some(&b'"') {
        return None;
    }
    let hashes = q - (pos + 1);
    let mut k = q + 1;
    while k < bytes.len() {
        if bytes[k] == b'"'
            && bytes.len() - (k + 1) >= hashes
            && bytes[k + 1..k + 1 + hashes].iter().all(|&c| c == b'#')
        {
            return Some(k + 1 + hashes);
        }
        k += step(code, k);
    }
    Some(bytes.len())
}

fn scan_py_prefixed_string(code: &str, i: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let first = bytes[i].to_ascii_lowercase();
    if !matches!(first, b'r' | b'f' | b'b' | b'u') {
        return None;
    }
    let next = *bytes.get(i + 1)?;
    let j = if matches!(next, b'"' | b'\'') {
        i + 1
    } else {
        let pair = [first, next.to_ascii_lowercase()];
        if !matches!(&pair, b"rb" | b"br" | b"rf" | b"fr") {
            return None;
        }
        i + 2
    };
    let q = *bytes.get(j)?;
    matches!(q, b'"' | b'\'').then(|| {
        let triple = is_triple(bytes, j, q);
        scan_delimited(code, j + if triple { 3 } else { 1 }, q, triple, true)
    })
}

fn scan_delimited(code: &str, mut i: usize, quote: u8, triple: bool, escapes: bool) -> usize {
    let bytes = code.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            if !triple {
                return i + 1;
            }
            if is_triple(bytes, i, quote) {
                let extra = (0..3)
                    .take_while(|&d| bytes.get(i + 3 + d) == Some(&quote))
                    .count();
                return i + 3 + if extra <= 2 { extra } else { 0 };
            }
        }
        i += if escapes && b == b'\\' && i + 1 < bytes.len() {
            1 + step(code, i + 1)
        } else {
            step(code, i)
        };
    }
    bytes.len()
}

fn scan_block_comment(bytes: &[u8], mut i: usize, nested: bool) -> usize {
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if nested && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn scan_bracket_attr(code: &str, mut i: usize) -> usize {
    let bytes = code.as_bytes();
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' => i = scan_delimited(code, i + 1, b'"', false, true),
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            b'\n' => break,
            b if b >= 0x80 => i += char_len(code, i),
            b if is_ident_start(b) => {
                let at_boundary = i == 0 || !is_ident_cont(&bytes[i - 1]);
                i = if at_boundary && let Some(end) = scan_rust_raw_string(code, i) {
                    end
                } else {
                    scan_ident(bytes, i)
                };
            }
            _ => i += 1,
        }
    }
    i
}

fn scan_toml_header(bytes: &[u8], i: usize) -> usize {
    let double = bytes.get(i + 1) == Some(&b'[');
    let mut j = i + if double { 2 } else { 1 };
    while j < bytes.len() && bytes[j] != b'\n' && bytes[j] != b'\r' {
        if bytes[j] == b']' {
            if double && bytes.get(j + 1) == Some(&b']') {
                return j + 2;
            }
            if !double {
                return j + 1;
            }
        }
        j += 1;
    }
    j
}

fn scan_shell_var(bytes: &[u8], i: usize) -> Option<usize> {
    let next = *bytes.get(i + 1)?;
    if next == b'{' {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(if bytes.get(j) == Some(&b'}') {
            j + 1
        } else {
            j
        });
    }
    if is_ident_start(next) {
        return Some(scan_ident(bytes, i + 1));
    }
    if next.is_ascii_digit() || matches!(next, b'?' | b'@' | b'*' | b'#' | b'$' | b'!') {
        return Some(i + 2);
    }
    None
}

fn scan_number(bytes: &[u8], i: usize, lang: Lang) -> usize {
    let mut j = i + usize::from(bytes[i] == b'-');
    if bytes[j] == b'0'
        && let Some(r) = bytes.get(j + 1).copied()
        && matches!(r, b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        j = scan_while(bytes, j + 2, |c| c.is_ascii_hexdigit() || c == b'_');
    } else {
        let dec = |c: u8| c.is_ascii_digit() || c == b'_';
        j = scan_while(bytes, j, dec);
        if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) {
            j = scan_while(bytes, j + 2, dec);
        }
        if bytes.get(j).is_some_and(|c| matches!(c, b'e' | b'E')) {
            let k = j + 1 + usize::from(bytes.get(j + 1).is_some_and(|c| matches!(c, b'+' | b'-')));
            if bytes.get(k).is_some_and(u8::is_ascii_digit) {
                j = scan_while(bytes, k + 1, dec);
            }
        }
    }
    if lang == Lang::Rust {
        j = scan_ident(bytes, j);
    }
    j
}

fn scan_while(bytes: &[u8], mut i: usize, pred: impl Fn(u8) -> bool) -> usize {
    while bytes.get(i).copied().is_some_and(&pred) {
        i += 1;
    }
    i
}

fn scan_to_eol(bytes: &[u8], i: usize) -> usize {
    scan_while(bytes, i, |c| c != b'\n' && c != b'\r')
}

fn scan_ident(bytes: &[u8], i: usize) -> usize {
    scan_while(bytes, i, |c| c.is_ascii_alphanumeric() || c == b'_')
}

fn followed_by_byte(bytes: &[u8], i: usize, target: u8) -> bool {
    bytes.get(scan_while(bytes, i, |c| matches!(c, b' ' | b'\t'))) == Some(&target)
}

fn followed_by_yaml_colon(bytes: &[u8], i: usize) -> bool {
    let j = scan_while(bytes, i, |c| matches!(c, b' ' | b'\t'));
    bytes.get(j) == Some(&b':')
        && matches!(bytes.get(j + 1), None | Some(b' ' | b'\t' | b'\r' | b'\n'))
}

fn is_triple(bytes: &[u8], i: usize, quote: u8) -> bool {
    bytes.get(i..i + 3) == Some(&[quote, quote, quote])
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || *b == b'_'
}

fn starts_ascii_upper(word: &str) -> bool {
    word.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
}

fn step(code: &str, i: usize) -> usize {
    if code.as_bytes()[i] < 0x80 {
        1
    } else {
        char_len(code, i)
    }
}

fn char_len(code: &str, i: usize) -> usize {
    code[i..].chars().next().map_or(1, char::len_utf8)
}

#[cfg(test)]
#[path = "syntax_tests.rs"]
mod tests;
