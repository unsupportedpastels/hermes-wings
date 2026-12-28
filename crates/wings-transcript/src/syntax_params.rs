//! Colors that depend on where a word stands, not on the word: the parameters of a function, and
//! the commands of a shell line. Both follow what Desktop's highlighter shows.

use std::ops::Range;

use super::{Lang, TokenKind, TokenSpan, is_ident_start, scan_ident};

/// Colors the parameters of the functions that `code` declares.
pub(super) fn mark_params(code: &str, lang: Lang, out: &mut Vec<TokenSpan>) {
    if !matches!(lang, Lang::Rust | Lang::Js | Lang::Python) {
        return;
    }
    let scan = Scan::new(code.as_bytes(), lang, out);
    let mut found = Vec::new();
    for (at, kind) in out.iter_mut() {
        let word = &code[at.clone()];
        let declares = matches!(
            (lang, word),
            (Lang::Rust, "fn") | (Lang::Js, "function") | (Lang::Python, "def")
        );
        if declares && *kind == TokenKind::Keyword {
            let list = scan.after_name(at.end).and_then(|open| scan.pair(open));
            found.extend(list.into_iter().flat_map(|l| scan.names(l)));
        } else if lang == Lang::Js && *kind == TokenKind::Keyword && word == "=>" {
            found.extend(scan.arrow(at.start));
        } else if lang == Lang::Js
            && (*kind == TokenKind::Function || matches!(word, "get" | "set"))
        {
            // A method: its list is followed by a body. `get` can be the name of one.
            let list = scan.pair(at.end).filter(|l| scan.opens_body(l.end + 1));
            if list.is_some() {
                *kind = TokenKind::Function;
            }
            found.extend(list.into_iter().flat_map(|l| scan.names(l)));
        }
    }
    for name in found {
        let slot = out.partition_point(|(r, _)| r.start < name.start);
        match out.get_mut(slot).filter(|(r, _)| r.start == name.start) {
            Some((_, TokenKind::Keyword | TokenKind::Constant)) => {}
            Some(span) => *span = (name, TokenKind::Type),
            None => out.insert(slot, (name, TokenKind::Type)),
        }
    }
}

struct Scan<'a> {
    bytes: &'a [u8],
    lang: Lang,
    /// Text that is not code, in order.
    skip: Vec<Range<usize>>,
    /// Each opening bracket with its closing one, in order.
    pairs: Vec<(usize, usize)>,
}

impl<'a> Scan<'a> {
    fn new(bytes: &'a [u8], lang: Lang, tokens: &[TokenSpan]) -> Self {
        let skip = tokens
            .iter()
            .filter(|(_, k)| matches!(k, TokenKind::Comment | TokenKind::String))
            .map(|(r, _)| r.clone())
            .collect();
        let mut scan = Self {
            bytes,
            lang,
            skip,
            pairs: Vec::new(),
        };
        let (mut open, mut i) = (Vec::new(), 0);
        while let Some(at) = scan.code_from(i) {
            match bytes[at] {
                b'(' | b'[' | b'{' => open.push(at),
                b')' | b']' | b'}' => {
                    if let Some(from) = open.pop() {
                        scan.pairs.push((from, at));
                    }
                }
                _ => {}
            }
            i = at + 1;
        }
        scan.pairs.sort_unstable();
        scan
    }

    /// The first byte of code at or after `i`.
    fn code_from(&self, i: usize) -> Option<usize> {
        let mut i = i;
        let from = self.skip.partition_point(|r| r.end <= i);
        for range in &self.skip[from..] {
            if range.start > i {
                break;
            }
            i = range.end;
        }
        (i < self.bytes.len()).then_some(i)
    }

    fn next(&self, mut i: usize) -> Option<usize> {
        loop {
            i = self.code_from(i)?;
            if !self.bytes[i].is_ascii_whitespace() {
                return Some(i);
            }
            i += 1;
        }
    }

    /// What the bracket at `open` holds.
    fn pair(&self, open: usize) -> Option<Range<usize>> {
        let at = self.pairs.binary_search_by_key(&open, |p| p.0).ok()?;
        Some(open + 1..self.pairs[at].1)
    }

    /// The `(` of the parameter list, past the name and its generics.
    fn after_name(&self, i: usize) -> Option<usize> {
        let mut at = self.next(i)?;
        if self.bytes[at] == b'*' {
            at = self.next(at + 1)?;
        }
        if is_ident_start(self.bytes[at]) {
            at = self.next(scan_ident(self.bytes, at))?;
        }
        if self.bytes[at] == b'<' {
            at = self.next(self.past_angles(at)?)?;
        }
        (self.bytes[at] == b'(').then_some(at)
    }

    /// Just past the `>` that closes the `<` at `i`.
    fn past_angles(&self, mut i: usize) -> Option<usize> {
        let mut depth = 0usize;
        loop {
            i = self.code_from(i)?;
            match self.bytes[i] {
                b'<' => depth += 1,
                b'>' if !matches!(self.bytes[i - 1], b'-' | b'=') => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                b';' => return None,
                _ => {}
            }
            i += 1;
        }
    }

    /// True when a `{` follows, with at most a return type before it.
    fn opens_body(&self, i: usize) -> bool {
        let Some(at) = self.next(i) else {
            return false;
        };
        if self.bytes[at] != b':' {
            return self.bytes[at] == b'{';
        }
        let kind = &self.bytes[at + 1..];
        let part = |b: &&u8| b.is_ascii_alphanumeric() || b" <>[]|.,_".contains(*b);
        let len = kind.iter().take_while(part).count();
        kind[..len].iter().any(u8::is_ascii_alphanumeric) && kind.get(len) == Some(&b'{')
    }

    /// The parameters before the `=>` at `arrow`.
    fn arrow(&self, arrow: usize) -> Vec<Range<usize>> {
        let before = self.bytes[..arrow].trim_ascii_end();
        let end = before.len();
        if before.last() == Some(&b')') {
            let list = self.pairs.iter().find(|p| p.1 + 1 == end);
            return list.map_or_else(Vec::new, |p| self.names(p.0 + 1..p.1));
        }
        let word = before.iter().rev();
        let len = word
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
            .count();
        let named = len > 0 && is_ident_start(before[end - len]);
        named.then(|| end - len..end).into_iter().collect()
    }

    /// The names a parameter list introduces.
    fn names(&self, list: Range<usize>) -> Vec<Range<usize>> {
        let mut names = Vec::new();
        let mut i = list.start;
        while let Some(at) = self.next(i).filter(|at| *at < list.end) {
            self.name(at, &mut names);
            let Some(comma) = self.comma(at, list.end) else {
                break;
            };
            i = comma + 1;
        }
        names
    }

    /// The name, or the names of a pattern, of the parameter at `i`.
    fn name(&self, mut i: usize, names: &mut Vec<Range<usize>>) {
        loop {
            let b = self.bytes[i];
            if self.lang == Lang::Js && matches!(b, b'{' | b'[') {
                names.extend(self.pair(i).into_iter().flat_map(|l| self.names(l)));
                return;
            }
            let end = if is_ident_start(b) {
                let end = scan_ident(self.bytes, i);
                let words: &[&[u8]] = match self.lang {
                    Lang::Rust => &[b"mut", b"ref"],
                    Lang::Js => &[b"private", b"public", b"protected", b"readonly"],
                    _ => &[],
                };
                let more = self
                    .next(end)
                    .is_some_and(|n| is_ident_start(self.bytes[n]));
                if !(more && words.contains(&&self.bytes[i..end])) {
                    names.push(i..end);
                    return;
                }
                end
            } else if matches!(b, b'*' | b'.' | b'&') {
                i + 1
            } else {
                return;
            };
            match self.next(end) {
                Some(next) => i = next,
                None => return,
            }
        }
    }

    /// The next comma outside of any bracket.
    fn comma(&self, mut i: usize, end: usize) -> Option<usize> {
        let mut angles = 0usize;
        loop {
            i = self.code_from(i).filter(|at| *at < end)?;
            match self.bytes[i] {
                b',' if angles == 0 => return Some(i),
                b'<' => angles += 1,
                b'>' if !matches!(self.bytes[i - 1], b'-' | b'=') => {
                    angles = angles.saturating_sub(1);
                }
                b'(' | b'[' | b'{' => i = self.pair(i)?.end,
                _ => {}
            }
            i += 1;
        }
    }
}

/// Colors a shell script: the word that runs, not its arguments.
///
/// `tokens` gives the strings and comments; everything else is decided here.
pub(super) fn mark_shell(code: &str, tokens: &[TokenSpan]) -> Vec<TokenSpan> {
    let bytes = code.as_bytes();
    let mut out: Vec<TokenSpan> = Vec::with_capacity(tokens.len());
    let text = |t: &&TokenSpan| matches!(t.1, TokenKind::Comment | TokenKind::String);
    let mut texts = tokens.iter().filter(text).cloned().peekable();
    // Whether the next word runs, and whether `NAME=value` may stand here.
    let (mut runs, mut assigns) = (true, true);
    let mut i = 0;
    while i < bytes.len() {
        if let Some(text) = texts.next_if(|t| t.0.start == i) {
            i = text.0.end;
            if text.1 == TokenKind::String {
                (runs, assigns) = (false, false);
            }
            out.push(text);
            continue;
        }
        let word = word_end(bytes, i, texts.peek().map(|t| t.0.start));
        if word > i {
            let raw = &code[i..word];
            // `a)` in a `case` is a pattern.
            let pattern = bytes.get(word) == Some(&b')') && !raw.contains(['=', '$']);
            let name = raw.split_once('=').map(|(name, _)| name);
            let named = name.is_some_and(|n| {
                !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            });
            if runs && Lang::Shell.is_keyword(raw) {
                out.push((i..word, TokenKind::Keyword));
                let lists = matches!(raw, "export" | "local" | "readonly");
                let ends = matches!(raw, "fi" | "done" | "esac");
                let names = matches!(raw, "for" | "select" | "case" | "function" | "return");
                (runs, assigns) = (!(lists || ends || names), lists || !(ends || names));
            } else if raw == "in" {
                out.push((i..word, TokenKind::Keyword));
            } else if (runs || assigns) && named {
                let eq = i + name.map_or(0, str::len);
                out.push((eq..eq + 1, TokenKind::Keyword));
                plain_word(bytes, eq + 1..word, &mut out);
            } else if runs && is_command(raw) && !(pattern && opens_case(&out, code)) {
                out.push((i..word, TokenKind::Function));
                (runs, assigns) = (false, false);
            } else {
                plain_word(bytes, i..word, &mut out);
                (runs, assigns) = (false, false);
            }
            i = word;
            continue;
        }
        let b = bytes[i];
        let end = match b {
            b'\\' => (i + 1 + usize::from(i + 1 < bytes.len())).min(bytes.len()),
            b'$' if bytes.get(i + 1) == Some(&b'(') => i + 2,
            _ => i + 1,
        };
        match b {
            b'\n' => (runs, assigns) = (true, true),
            b'(' | b'{' | b'`' => (runs, assigns) = (true, true),
            b')' | b'}' => (runs, assigns) = (false, false),
            b'$' => {
                out.push((i..end, TokenKind::Keyword));
                (runs, assigns) = (true, true);
            }
            b';' | b'|' | b'&' | b'<' | b'>' => {
                // `>&` and `<<` redirect; the rest starts another command.
                let redirect = matches!(b, b'<' | b'>') || i > 0 && bytes[i - 1] == b'>';
                match out.last_mut() {
                    Some((r, TokenKind::Keyword)) if r.end == i && is_operator(bytes[r.start]) => {
                        r.end = end;
                    }
                    _ => out.push((i..end, TokenKind::Keyword)),
                }
                (runs, assigns) = (!redirect, !redirect);
            }
            _ => {}
        }
        // Stay on a character boundary after an escape.
        i = (end..=bytes.len())
            .find(|e| code.is_char_boundary(*e))
            .unwrap_or(bytes.len());
    }
    out
}

fn is_operator(b: u8) -> bool {
    matches!(b, b';' | b'|' | b'&' | b'<' | b'>')
}

/// True while the last keyword leaves a `case` open for a pattern.
fn opens_case(out: &[TokenSpan], code: &str) -> bool {
    let mut words = out.iter().rev().filter(|t| t.1 == TokenKind::Keyword);
    let last = words.find(|t| !code[t.0.clone()].starts_with([' ', '|']));
    last.is_some_and(|t| matches!(&code[t.0.clone()], "in" | ";;"))
}

fn is_command(word: &str) -> bool {
    let first = word.bytes().next().unwrap_or(b'[');
    first.is_ascii_alphabetic() || matches!(first, b'.' | b'/' | b'_' | b'~') || first >= 0x80
}

/// End of the word at `i`, which stops at a quote, an operator or a space. `${x}` is part of it.
fn word_end(bytes: &[u8], i: usize, text: Option<usize>) -> usize {
    let stop = text.unwrap_or(bytes.len());
    let mut j = i;
    while j < stop {
        match bytes[j] {
            b'$' if bytes.get(j + 1) == Some(&b'{') => {
                let close = bytes[j..stop].iter().position(|b| *b == b'}');
                j += close.map_or(2, |n| n + 1);
                continue;
            }
            b'$' if bytes.get(j + 1) == Some(&b'(') => break,
            b if b.is_ascii_whitespace() => break,
            b'(' | b')' | b'{' | b'}' | b'`' | b'\\' => break,
            b if is_operator(b) => break,
            _ => j += 1,
        }
    }
    j.min(stop)
}

/// An argument: only its `${` and `}`, and a number that is all of it, have a color.
fn plain_word(bytes: &[u8], word: Range<usize>, out: &mut Vec<TokenSpan>) {
    if !word.is_empty() && bytes[word.clone()].iter().all(u8::is_ascii_digit) {
        out.push((word, TokenKind::Number));
        return;
    }
    let mut open = false;
    for j in word.clone() {
        if bytes[j] == b'$' && bytes.get(j + 1) == Some(&b'{') && j + 1 < word.end {
            out.push((j..j + 2, TokenKind::Keyword));
            open = true;
        } else if bytes[j] == b'}' && open {
            out.push((j..j + 1, TokenKind::Keyword));
            open = false;
        }
    }
}
