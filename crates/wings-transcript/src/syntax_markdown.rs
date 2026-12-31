//! Syntax colors of an edited file, by its name (`lib/markdown-code.ts` `shikiLanguageForFilename`),
//! and the Markdown scanner only diffs use. Colors follow Desktop's highlighter
//! (`components/chat/highlight-engine.ts`).

use std::ops::Range;

use gpui::{FontStyle, FontWeight, HighlightStyle, SharedString};
use wings_tokens::code_colors;
use wings_ui::Theme;

use super::{HighlightedLineData, Lang, TokenKind, TokenSpan, parse_cache, scan_tokens};

/// Longest stretch of a line searched for the end of emphasis, code or a link.
const MAX_INLINE_BYTES: usize = 1_000;

/// The language a diff of `path` is colored in.
pub(crate) fn file_language(path: &str) -> Option<Lang> {
    let name = path.trim().rsplit(['/', '\\']).next().unwrap_or_default();
    let ext = match name.rfind('.') {
        Some(dot) if dot > 0 => &name[dot + 1..],
        _ => name,
    }
    .to_ascii_lowercase();
    Some(match ext.as_str() {
        "md" | "markdown" | "mdx" => Lang::Markdown,
        "cfg" | "ini" => Lang::Toml,
        "fish" => Lang::Shell,
        "json5" => Lang::Json,
        "mts" => Lang::Js,
        "pyi" => Lang::Python,
        "htm" => Lang::Markup,
        ext => Lang::from_tag(ext)?,
    })
}

/// How a Markdown token is drawn; `None` for tokens every language shares.
pub(super) fn style(kind: TokenKind, theme: &Theme) -> Option<HighlightStyle> {
    let bold = Some(FontWeight::BOLD);
    let italic = Some(FontStyle::Italic);
    let (color, font_weight, font_style) = match kind {
        TokenKind::Heading => (Some(code_colors::CONSTANT), bold, None),
        TokenKind::Strong => (None, bold, None),
        TokenKind::Emphasis => (None, None, italic),
        TokenKind::LinkText => (Some(code_colors::STRING), None, italic),
        _ => return None,
    };
    Some(HighlightStyle {
        color: color.map(|pair| theme.color(pair)),
        font_weight,
        font_style,
        ..HighlightStyle::default()
    })
}

/// The lines of `code` with their colors in `lang`.
pub(crate) fn highlight_file_lines(
    code: &str,
    lang: Lang,
    theme: &Theme,
) -> Vec<HighlightedLineData> {
    let tokens = if parse_cache::is_huge_code(code) {
        parse_cache::empty_tokens()
    } else {
        parse_cache::get_or_insert_syntax_tokens(lang, code, || scan_tokens(code, lang))
    };
    super::slice_line_mapped(code, &tokens, |kind| super::style_for(kind, theme))
        .into_iter()
        .map(|(line, spans)| (SharedString::from(line.to_owned()), spans))
        .collect()
}

fn push(out: &mut Vec<TokenSpan>, range: Range<usize>, kind: TokenKind) {
    if !range.is_empty() {
        out.push((range, kind));
    }
}

fn run(bytes: &[u8], i: usize, b: u8) -> usize {
    bytes[i..].iter().take_while(|c| **c == b).count()
}

/// Headings, list and quote marks, tables, comments and inline styles. A fenced block keeps the
/// colors of its own language.
pub(super) fn scan_markdown(code: &str) -> Vec<TokenSpan> {
    let (mut out, mut at) = (Vec::new(), 0);
    let mut fence: Option<(u8, usize, Option<Lang>, usize)> = None;
    for line in code.split('\n') {
        let end = at + line.len();
        let text = line.trim_start();
        let start = end - text.len();
        let bytes = text.as_bytes();
        let mark = match bytes.first() {
            Some(&b @ (b'`' | b'~')) => Some((b, run(bytes, 0, b))).filter(|(_, n)| *n >= 3),
            _ => None,
        };
        if let Some((b, n, lang, from)) = fence {
            if mark.is_some_and(|(c, m)| c == b && m >= n) {
                embedded(&mut out, code, from..at, lang);
                fence = None;
            }
        } else if let Some((b, n)) = mark {
            let tag = text[n..].split_whitespace().next().unwrap_or_default();
            fence = Some((b, n, Lang::from_tag(tag), (end + 1).min(code.len())));
        } else {
            scan_line(&mut out, code, start..end);
        }
        at = end + 1;
    }
    if let Some((_, _, lang, from)) = fence {
        embedded(&mut out, code, from..code.len(), lang);
    }
    out
}

fn embedded(out: &mut Vec<TokenSpan>, code: &str, range: Range<usize>, lang: Option<Lang>) {
    let Some(lang) = lang else { return };
    for (span, kind) in scan_tokens(&code[range.clone()], lang) {
        push(out, range.start + span.start..range.start + span.end, kind);
    }
}

fn scan_line(out: &mut Vec<TokenSpan>, code: &str, line: Range<usize>) {
    let text = &code[line.clone()];
    let bytes = text.as_bytes();
    let hashes = run(bytes, 0, b'#');
    if (1..=6).contains(&hashes) && matches!(bytes.get(hashes), None | Some(b' ' | b'\t')) {
        return push(out, line, TokenKind::Heading);
    }
    let mut i = 0;
    while bytes.get(i) == Some(&b'>') {
        let end = i + 1 + usize::from(bytes.get(i + 1) == Some(&b' '));
        push(out, line.start + i..line.start + end, TokenKind::Keyword);
        i = end;
    }
    let digits = bytes[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    let marker = match bytes.get(i + digits) {
        Some(b'-' | b'*' | b'+') if digits == 0 => 1,
        Some(b'.' | b')') if (1..=9).contains(&digits) => digits + 1,
        _ => 0,
    };
    if marker > 0 && bytes.get(i + marker) == Some(&b' ') {
        let end = i + marker + 1;
        push(out, line.start + i..line.start + end, TokenKind::Type);
        i = end;
    }
    let table = bytes.first() == Some(&b'|');
    scan_inline(out, code, line.start + i..line.end, table);
}

/// `code[from..end]`, cut to what one search may cover.
fn ahead(code: &str, from: usize, end: usize) -> &str {
    let mut stop = end.min(from + MAX_INLINE_BYTES);
    while !code.is_char_boundary(stop) {
        stop -= 1;
    }
    &code[from..stop]
}

fn scan_inline(out: &mut Vec<TokenSpan>, code: &str, range: Range<usize>, table: bool) {
    let (bytes, end) = (code.as_bytes(), range.end);
    let mut i = range.start;
    while i < end {
        let found = match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'`' => {
                let n = run(&bytes[..end], i, b'`');
                let close = ahead(code, i + n, end).find(&code[i..i + n]);
                if close.is_none() {
                    i += n;
                    continue;
                }
                close.map(|c| (i + n + c + n, TokenKind::Constant))
            }
            b @ (b'*' | b'_') => {
                let n = run(&bytes[..end], i, b);
                let close = emphasis_end(code, i, n, end);
                if close.is_none() {
                    i += n;
                    continue;
                }
                let kind = if n > 1 {
                    TokenKind::Strong
                } else {
                    TokenKind::Emphasis
                };
                close.map(|c| (c, kind))
            }
            b'[' => {
                if let Some((mid, close)) = link(code, i, end) {
                    push(out, i + 1..mid, TokenKind::LinkText);
                    push(out, mid + 2..close, TokenKind::Constant);
                    i = close + 1;
                    continue;
                }
                None
            }
            b'<' if code[i..end].starts_with("<!--") => ahead(code, i + 4, end)
                .find("-->")
                .map(|c| (i + 4 + c + 3, TokenKind::Comment)),
            b'|' if table => Some((i + 1, TokenKind::Keyword)),
            _ => None,
        };
        match found {
            Some((stop, kind)) => {
                push(out, i..stop, kind);
                i = stop;
            }
            None => i += 1,
        }
    }
}

/// End of the emphasis that `n` marks open at `i`.
fn emphasis_end(code: &str, i: usize, n: usize, end: usize) -> Option<usize> {
    let (bytes, b) = (code.as_bytes(), code.as_bytes()[i]);
    let word = |at: Option<&u8>| at.is_some_and(|c| c.is_ascii_alphanumeric());
    let open = i + n;
    if n > 3 || open >= end || bytes[open].is_ascii_whitespace() {
        return None;
    }
    if b == b'_' && i > 0 && word(bytes.get(i - 1)) {
        return None;
    }
    let window = ahead(code, open, end).as_bytes();
    let mut j = 0;
    while j < window.len() {
        if window[j] != b {
            j += 1;
            continue;
        }
        let m = run(window, j, b);
        let after = open + j + m;
        if m == n
            && !window[j - 1].is_ascii_whitespace()
            && !(b == b'_' && after < end && word(bytes.get(after)))
        {
            return Some(after);
        }
        j += m;
    }
    None
}

/// Where the text and the target of the link at `i` end.
fn link(code: &str, i: usize, end: usize) -> Option<(usize, usize)> {
    let window = ahead(code, i + 1, end);
    let mid = window.find(['[', ']'])?;
    let target = window[mid..].strip_prefix("](")?;
    let close = target.find(')')?;
    let mid = i + 1 + mid;
    Some((mid, mid + 2 + close))
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;

    fn read(code: &str) -> Vec<(&str, TokenKind)> {
        let spans = scan_markdown(code);
        let mut last = 0;
        for (r, _) in &spans {
            assert!(r.start >= last && r.start < r.end, "{code:?} {spans:?}");
            last = r.end;
        }
        spans.into_iter().map(|(r, k)| (&code[r], k)).collect()
    }

    #[test]
    fn markdown_reads_like_desktops_highlighter() {
        assert_eq!(
            read("## Review `x` fixes"),
            [("## Review `x` fixes", Heading)]
        );
        assert_eq!(
            read("- **Docs:** see `a/b` and *it* _u_ __s__"),
            [
                ("- ", Type),
                ("**Docs:**", Strong),
                ("`a/b`", Constant),
                ("*it*", Emphasis),
                ("_u_", Emphasis),
                ("__s__", Strong),
            ]
        );
        assert_eq!(read("  * snake_case_name"), [("* ", Type)]);
        assert_eq!(read("12) two"), [("12) ", Type)]);
        assert_eq!(read("> quote **b**"), [("> ", Keyword), ("**b**", Strong)]);
        assert_eq!(
            read("[link](https://e.test/x)"),
            [("link", LinkText), ("https://e.test/x", Constant)]
        );
        assert_eq!(read("<!-- note -->"), [("<!-- note -->", Comment)]);
        assert_eq!(read("| a |"), [("|", Keyword), ("|", Keyword)]);
        assert_eq!(read("```rust\nfn main() {}\n```\n# h")[0], ("fn", Keyword));
        assert_eq!(
            read("```rust\nfn main() {}\n```\n# h").last(),
            Some(&("# h", Heading))
        );
        assert!(read("---\n#tag 2 * 3 * 4 `open [x](y **").is_empty());
        read("é*ü* `\\ [é](ü) \\é **é** _é_ > \n```");
        read(&format!("*{}", "é".repeat(900)));
    }

    #[test]
    fn files_take_the_language_desktop_gives_them() {
        for (path, lang) in [
            ("/srv/notes/body_after.md", Some(Lang::Markdown)),
            ("C:\\notes\\README.MD", Some(Lang::Markdown)),
            ("a.mdx", Some(Lang::Markdown)),
            ("src/a.rs", Some(Lang::Rust)),
            ("setup.cfg", Some(Lang::Toml)),
            ("a.jsonc", Some(Lang::Json)),
            ("notes", None),
            ("a.txt", None),
            ("/srv/v1.2/notes", None),
        ] {
            assert_eq!(file_language(path), lang, "{path}");
        }
        // Fenced Markdown in a reply stays as it was.
        assert!(!super::super::is_known_language("markdown"));
        for theme in [Theme::dark(), Theme::light()] {
            let lines = highlight_file_lines("# h\n**b**", Lang::Markdown, &theme);
            assert_eq!(
                lines[0].1[0].1.color,
                Some(theme.color(code_colors::CONSTANT))
            );
            assert_eq!(lines[1].1[0].1.font_weight, Some(FontWeight::BOLD));
        }
    }
}
