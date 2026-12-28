//! Syntactic raw HTML comment and tag scanning for inline markdown parsing.

const fn is_attr_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || matches!(b, b'_' | b':')
}

const fn is_attr_name_cont(b: u8) -> bool {
    is_attr_name_start(b) || b.is_ascii_digit() || matches!(b, b'.' | b'-')
}

const fn is_unquoted_attr_val(b: u8) -> bool {
    !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
}

fn scan_tag_tail(
    bytes: &[u8],
    start: usize,
    is_close: bool,
    is_br_name: bool,
    no_gt: &mut bool,
) -> Option<(bool, usize)> {
    let mut pos = start;
    let mut has_attrs = false;
    let mut saw_line_ws = false;
    loop {
        let ws_start = pos;
        while let Some(&b) = bytes.get(pos) {
            if !b.is_ascii_whitespace() {
                break;
            }
            saw_line_ws |= !matches!(b, b' ' | b'\t');
            pos += 1;
        }
        let Some(&ch) = bytes.get(pos) else {
            *no_gt = true;
            return None;
        };
        if ch == b'>' {
            return Some((is_br_name && !has_attrs && !saw_line_ws, pos + 1));
        }
        if !is_close && ch == b'/' && bytes.get(pos + 1) == Some(&b'>') {
            return Some((is_br_name && !has_attrs && !saw_line_ws, pos + 2));
        }
        if is_close || pos == ws_start || !is_attr_name_start(ch) {
            return None;
        }
        has_attrs = true;
        pos += 1;
        while bytes.get(pos).is_some_and(|&b| is_attr_name_cont(b)) {
            pos += 1;
        }
        let after_name = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            pos = after_name;
            continue;
        }
        pos += 1;
        while bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
            pos += 1;
        }
        match bytes.get(pos) {
            Some(&quote @ (b'"' | b'\'')) => {
                let mut saw_gt = false;
                pos += 1;
                while let Some(&b) = bytes.get(pos) {
                    if b == quote {
                        break;
                    }
                    saw_gt |= b == b'>';
                    pos += 1;
                }
                if bytes.get(pos) != Some(&quote) {
                    if !saw_gt {
                        *no_gt = true;
                    }
                    return None;
                }
                pos += 1;
            }
            Some(&b) if is_unquoted_attr_val(b) => {
                pos += 1;
                while bytes.get(pos).is_some_and(|&c| is_unquoted_attr_val(c)) {
                    pos += 1;
                }
            }
            None => {
                *no_gt = true;
                return None;
            }
            Some(_) => return None,
        }
    }
}

/// Scans an HTML comment (`<!-- ... -->`) or syntactically valid raw HTML open/close tag
/// starting at byte 0 of `rest` using the caller's `no_gt` / `no_comment_end` EOF latches.
///
/// Returns `Some((is_br, consumed_bytes))` where `is_br` is `true` strictly for attribute-free
/// `<br>` / `<br/>` / `<br />` tags (ASCII case-insensitive). All other valid tags and comments
/// return `is_br == false` so the caller emits them verbatim as literal plain text without
/// interpreting attributes as markdown or autolinks. Malformed tag tails (such as compact
/// comparisons like `x<y **and** z>0`) return `None` so inline parsing proceeds normally.
pub(crate) fn parse_raw_html_token(
    rest: &str,
    no_gt: &mut bool,
    no_comment_end: &mut bool,
) -> Option<(bool, usize)> {
    if let Some(after) = rest.strip_prefix("<!--") {
        if *no_comment_end {
            return None;
        }
        return match after.find("-->") {
            Some(end) => Some((false, 4 + end + 3)),
            None => {
                *no_comment_end = true;
                None
            }
        };
    }
    if *no_gt {
        return None;
    }
    let bytes = rest.as_bytes();
    let is_close = bytes.get(1) == Some(&b'/');
    let name_start = if is_close { 2 } else { 1 };
    if !bytes.get(name_start)?.is_ascii_alphabetic() {
        return None;
    }
    let mut end = name_start + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b':' | b'_' | b'-'))
    {
        end += 1;
    }
    let is_br_name = !is_close && rest[name_start..end].eq_ignore_ascii_case("br");
    match bytes.get(end) {
        Some(&b'>') => Some((is_br_name, end + 1)),
        Some(&b'/') if !is_close && bytes.get(end + 1) == Some(&b'>') => {
            Some((is_br_name, end + 2))
        }
        Some(&b) if b.is_ascii_whitespace() => {
            scan_tag_tail(bytes, end, is_close, is_br_name, no_gt)
        }
        _ => None,
    }
}
