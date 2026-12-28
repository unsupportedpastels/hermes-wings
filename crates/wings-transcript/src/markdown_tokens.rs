//! Where a line of prose, a link or inline code may break.

/// Splits inline text on breakable whitespace while keeping every byte intact so
/// wrapped flex rows break at word boundaries without losing leading/trailing spaces.
pub(crate) fn split_inline_text_tokens(text: &str) -> Vec<&str> {
    let is_ws = |ch: char| ch.is_whitespace() && ch != '\u{00a0}';
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some(&(start, first)) = chars.peek() {
        if !is_ws(first) {
            while chars.next_if(|&(_, ch)| !is_ws(ch)).is_some() {}
        }
        while chars.next_if(|&(_, ch)| is_ws(ch)).is_some() {}
        let end = chars.peek().map_or(text.len(), |&(idx, _)| idx);
        tokens.push(&text[start..end]);
    }
    tokens
}

fn split_hyphen_tokens(text: &str, allow_leading: bool) -> Vec<&str> {
    let mut out = Vec::new();
    for token in split_inline_text_tokens(text) {
        let (mut start, mut seen) = (0, allow_leading);
        let mut chars = token.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            if ch != '-' {
                seen = true;
            } else if seen
                && chars
                    .peek()
                    .is_some_and(|&(_, next)| next != '-' && !next.is_whitespace())
            {
                out.push(&token[start..=idx]);
                start = idx + 1;
                seen = allow_leading;
            }
        }
        if start < token.len() {
            out.push(&token[start..]);
        }
    }
    out
}

/// Splits a plain link label at breakable whitespace and medial ASCII hyphens while
/// keeping every byte intact so `flex_wrap` paragraphs break links like prose (`wrap-anywhere`).
pub(crate) fn split_inline_link_tokens(label: &str) -> Vec<&str> {
    split_hyphen_tokens(label, false)
}

/// Splits inline code at breakable whitespace and after runs of ASCII hyphens followed by
/// a non-hyphen, non-whitespace character in a single `O(N)` pass, keeping every byte intact.
pub(crate) fn split_inline_code_tokens(code: &str) -> Vec<&str> {
    split_hyphen_tokens(code, true)
}
