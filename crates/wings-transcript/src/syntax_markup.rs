//! Patches and markup, which are read by line and by tag instead of by word.

use std::ops::Range;

use super::{Lang, TokenKind, TokenSpan};

impl Lang {
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        let base = tag.split(',').next().unwrap_or_default().trim();
        let eq = |s: &str| base.eq_ignore_ascii_case(s);
        if ["rust", "rs"].into_iter().any(eq) {
            Some(Self::Rust)
        } else if [
            "ts",
            "tsx",
            "js",
            "jsx",
            "mjs",
            "cjs",
            "typescript",
            "javascript",
        ]
        .into_iter()
        .any(eq)
        {
            Some(Self::Js)
        } else if ["py", "python"].into_iter().any(eq) {
            Some(Self::Python)
        } else if ["sh", "bash", "zsh", "shell"].into_iter().any(eq) {
            Some(Self::Shell)
        } else if ["json", "jsonc"].into_iter().any(eq) {
            Some(Self::Json)
        } else if eq("toml") {
            Some(Self::Toml)
        } else if ["yaml", "yml"].into_iter().any(eq) {
            Some(Self::Yaml)
        } else if eq("sql") {
            Some(Self::Sql)
        } else if ["diff", "patch"].into_iter().any(eq) {
            Some(Self::Diff)
        } else if ["html", "xml", "svg"].into_iter().any(eq) {
            Some(Self::Markup)
        } else {
            None
        }
    }
}

fn push(out: &mut Vec<TokenSpan>, range: Range<usize>, kind: TokenKind) {
    if !range.is_empty() {
        out.push((range, kind));
    }
}

/// A patch: its headers, the `+` and `-` of a line, and the line after them.
pub(super) fn scan_diff(code: &str) -> Vec<TokenSpan> {
    use TokenKind::{Constant, Deleted, Function, Key, Keyword, Type};
    let (mut out, mut at) = (Vec::new(), 0);
    for line in code.split('\n') {
        let end = at + line.len();
        if let Some(rest) = line.strip_prefix("diff ") {
            push(&mut out, at..at + 4, Function);
            let flag = rest.split(' ').next().filter(|word| word.starts_with("--"));
            push(&mut out, at + 5..at + 5 + flag.map_or(0, str::len), Type);
        } else if line.starts_with("@@") {
            push(&mut out, at..end, Constant);
        } else if let Some(kind) = match line.as_bytes().first() {
            Some(b'+') => Some(Key),
            Some(b'-') => Some(Deleted),
            _ => None,
        } {
            let header = line.starts_with("+++ ") || line.starts_with("--- ");
            let mark = at + if header { 3 } else { 1 };
            push(&mut out, at..mark, Keyword);
            push(&mut out, mark..end, kind);
        }
        at = end + 1;
    }
    out
}

/// Markup: tags, their attributes and values, comments and entities.
pub(super) fn scan_markup(code: &str) -> Vec<TokenSpan> {
    let (bytes, mut out, mut i) = (code.as_bytes(), Vec::new(), 0);
    // Style sheets and scripts are not markup, so they are passed over.
    let mut raw_until: Option<&str> = None;
    while i < bytes.len() {
        let rest = &code[i..];
        if let Some(close) = raw_until.take() {
            i += rest.find(close).unwrap_or(rest.len());
            continue;
        }
        let through = |mark: &str| i + rest.find(mark).map_or(rest.len(), |at| at + mark.len());
        if rest.starts_with("<!--") {
            let end = through("-->");
            push(&mut out, i..end, TokenKind::Comment);
            i = end;
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            let end = through(">");
            push(&mut out, i..end, TokenKind::Key);
            i = end;
        } else if bytes[i] == b'<' {
            let name = i + 1 + usize::from(bytes.get(i + 1) == Some(&b'/'));
            let end = word_end(bytes, name);
            push(&mut out, name..end, TokenKind::Key);
            raw_until = match &code[i + 1..end] {
                "style" => Some("</style"),
                "script" => Some("</script"),
                _ => None,
            };
            i = if end > name {
                scan_attributes(code, end, &mut out)
            } else {
                i + 1
            };
        } else if bytes[i] == b'&' {
            let end = i
                + 1
                + rest[1..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'#')
                    .count();
            let closed = end > i + 1 && bytes.get(end) == Some(&b';');
            if closed {
                push(&mut out, i..end + 1, TokenKind::Constant);
            }
            i = end;
        } else {
            i += 1;
            while i < bytes.len() && !matches!(bytes[i], b'<' | b'&') {
                i += 1;
            }
        }
    }
    out
}

/// End of a tag's or attribute's name that starts at `i`.
fn word_end(bytes: &[u8], i: usize) -> usize {
    let ends = |b: &u8| b.is_ascii_whitespace() || b"=<>/\"'".contains(b);
    let len = bytes[i.min(bytes.len())..].iter().position(ends);
    len.map_or(bytes.len(), |len| i + len)
}

/// Reads attributes from `i` and returns the end of the tag.
fn scan_attributes(code: &str, mut i: usize, out: &mut Vec<TokenSpan>) -> usize {
    let (bytes, mut value) = (code.as_bytes(), false);
    while i < bytes.len() {
        match bytes[i] {
            b'>' => return i + 1,
            b'<' => return i,
            b'=' => (i, value) = (i + 1, true),
            quote @ (b'"' | b'\'') => {
                let close = bytes[i + 1..].iter().position(|b| *b == quote);
                let end = close.map_or(bytes.len(), |at| i + at + 2);
                push(out, i..end, TokenKind::String);
                (i, value) = (end, false);
            }
            b if b.is_ascii_whitespace() || b == b'/' => i += 1,
            _ => {
                let end = word_end(bytes, i);
                let kind = if value {
                    TokenKind::String
                } else {
                    TokenKind::Constant
                };
                push(out, i..end, kind);
                (i, value) = (end, false);
            }
        }
    }
    i
}

#[cfg(test)]
mod tests {
    use super::super::tokenize_code;
    use super::*;

    fn read<'a>(code: &'a str, lang: &str) -> Vec<(&'a str, TokenKind)> {
        let spans = tokenize_code(code, lang);
        spans
            .iter()
            .map(|(at, kind)| (&code[at.clone()], *kind))
            .collect()
    }

    #[test]
    fn a_patch_is_colored_by_line() {
        use TokenKind::{Constant, Deleted, Function, Key, Keyword, Type};
        let code = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old é\n+new\n same\n+";
        let want = [
            ("diff", Function),
            ("--git", Type),
            ("---", Keyword),
            (" a/x", Deleted),
            ("+++", Keyword),
            (" b/x", Key),
            ("@@ -1 +1 @@", Constant),
            ("-", Keyword),
            ("old é", Deleted),
            ("+", Keyword),
            ("new", Key),
            ("+", Keyword),
        ];
        assert_eq!(read(code, "diff"), want);
    }

    #[test]
    fn markup_is_colored_by_tag() {
        use TokenKind::{Comment, Constant, Key, String};
        let code = "<!DOCTYPE html><!-- é --><div class=\"a > b\" id=main hidden>T &amp; é &x</div>\
                    <style>.a { color: red }</style><br/>";
        let want = [
            ("<!DOCTYPE html>", Key),
            ("<!-- é -->", Comment),
            ("div", Key),
            ("class", Constant),
            ("\"a > b\"", String),
            ("id", Constant),
            ("main", String),
            ("hidden", Constant),
            ("&amp;", Constant),
            ("div", Key),
            ("style", Key),
            ("style", Key),
            ("br", Key),
        ];
        assert_eq!(read(code, "html"), want);
    }

    #[test]
    fn half_written_markup_is_read_while_it_streams() {
        let code = "<!-- a --><a href=\"é\" b='c'>&é;<style>é</style><";
        for (end, _) in code.char_indices() {
            read(&code[..end], "html");
        }
    }
}
