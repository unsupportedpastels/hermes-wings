//! Inline token/URL redaction helpers and monotone enclosing double-quote tracker
//! for `runtime::sanitize_error_message`.
use super::{
    SENSITIVE_KEYS, TOKEN_LEAD, TOKEN_TRAIL, has_non_port_colon, redact_display_url, strip_ci,
};

/// Tracks the enclosing unescaped `"` span in a string in strictly linear time
/// across monotonically advancing byte offsets.
#[derive(Default)]
pub(super) struct DqState {
    cur: usize,
    end: Option<usize>,
    miss: bool,
}

impl DqState {
    pub(super) fn step_to(&mut self, b: &[u8], to: usize) {
        if let Some(e) = self.end
            && to > e
        {
            self.cur = self.cur.max(e + 1);
            self.end = None;
        }
        while self.cur < to && !self.miss {
            if let Some(e) = self.end {
                if to <= e {
                    self.cur = to;
                    return;
                }
                self.cur = e + 1;
                self.end = None;
                continue;
            }
            if b[self.cur] == b'\\' && self.cur + 1 < b.len() {
                self.cur += 1 + usize::from(b[self.cur + 1].is_ascii());
            } else if b[self.cur] == b'"' {
                match find_unescaped_quote_bytes(&b[self.cur + 1..], b'"') {
                    Some(rel) => self.end = Some(self.cur + 1 + rel),
                    None => self.miss = true,
                }
                self.cur += 1;
            } else {
                self.cur += 1;
            }
        }
    }

    pub(super) fn skip_to(&mut self, to: usize) {
        if to > self.cur {
            self.cur = to;
            if self.end.is_some_and(|e| to > e) {
                self.end = None;
            }
        }
    }

    pub(super) fn limit_for(&self, pos: usize) -> Option<usize> {
        self.end.filter(|&e| pos < e)
    }
}

pub(super) fn open_quote_in(lead: &str, part: &str) -> Option<u8> {
    let qi = lead.find(['"', '\''])?;
    let q = lead.as_bytes()[qi];
    find_unescaped_quote(&part[qi + 1..], q)
        .is_none()
        .then_some(q)
}

pub(super) fn split_token_punctuation(w: &str) -> (&str, &str, &str) {
    let a = w.trim_start_matches(TOKEN_LEAD);
    let n = w.len() - a.len();
    let c = a.trim_end_matches(TOKEN_TRAIL);
    (&w[..n], c, &w[n + c.len()..])
}

pub(super) fn auth_scheme(s: &str) -> u8 {
    let c = s.trim_matches(['"', '\'']);
    let has = |l: &str| l.split(',').any(|k| c.eq_ignore_ascii_case(k));
    if has("bearer,basic") {
        1
    } else if c.eq_ignore_ascii_case("token") {
        2
    } else {
        u8::from(has("apikey,api-key,digest,dpop,oauth,hmac,hawk")) * 3
    }
}

pub(super) fn auth_next(is_hdr: bool, sch: u8) -> u8 {
    u8::from(matches!(sch, 1 | 2) || (is_hdr && sch == 3))
}

pub(super) fn looks_like_secret(s: &str) -> bool {
    let c = |b: u8| b.is_ascii_digit() || b.is_ascii_uppercase() || b"_-.".contains(&b);
    s.len() >= 12 || s.bytes().any(c)
}

fn eq_key(raw: &str, canon: &str) -> bool {
    let it = raw.bytes().filter(|b| !b"_-".contains(b));
    it.map(|b| b.to_ascii_lowercase()).eq(canon.bytes())
}

pub(super) fn is_quote_closed(l: &str, t: &str) -> bool {
    (l.contains('"') && t.contains('"')) || (l.contains('\'') && t.contains('\''))
}

fn url_scheme_len(s: &str) -> Option<usize> {
    ["https://", "http://", "wss://", "ws://"]
        .into_iter()
        .find_map(|p| strip_ci(s, p).map(|_| p.len()))
}

fn scan_url_end(s: &str, pos: usize, scheme_len: usize, no_at_end: &mut usize) -> usize {
    let (bytes, scheme_abs) = (s.as_bytes(), pos + scheme_len);
    let (mut i, mut in_query, mut seen_at) = (scheme_abs, false, false);
    let (mut first_slash, mut first_soft) = (None, None);
    while i < bytes.len() {
        if bytes[i] == b'[' && strip_ci(&s[i..], "[redacted]").is_some() {
            i += 10;
            continue;
        }
        let b = bytes[i];
        if b.is_ascii_whitespace() || b"\"')]}><{".contains(&b) {
            break;
        }
        if !in_query {
            match b {
                b'?' | b'#' => {
                    if let Some(soft) = first_soft {
                        *no_at_end = i;
                        return soft - pos;
                    }
                    in_query = true;
                }
                b'@' => (seen_at, first_soft) = (true, None),
                b'/' if first_slash.is_none() && !seen_at => first_slash = Some(i),
                b',' | b';' | b'&' => {
                    if let Some(soft) = first_soft {
                        if url_scheme_len(&s[i + 1..]).is_some() {
                            *no_at_end = i;
                            return soft - pos;
                        }
                    } else if seen_at
                        || i < *no_at_end
                        || !has_non_port_colon(&s[scheme_abs..first_slash.unwrap_or(i)])
                        || url_scheme_len(&s[i + 1..]).is_some()
                    {
                        return i - pos;
                    } else {
                        first_soft = Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    first_soft.map_or(i - pos, |soft| {
        *no_at_end = i;
        soft - pos
    })
}

pub(super) fn sanitize_inline(
    text: &str,
    base: usize,
    s: &str,
    dq: &mut DqState,
    out: &mut String,
) -> (u8, Option<u8>) {
    let bytes = s.as_bytes();
    let (mut pos, mut no_at_end, mut redact_next, mut open_quote) = (0, 0, 0u8, None);
    while pos < bytes.len() {
        let can_start_url = pos == 0 || b"=:([{\"',;&?#<".contains(&bytes[pos - 1]);
        if can_start_url && let Some(scheme_len) = url_scheme_len(&s[pos..]) {
            let rel_end = scan_url_end(s, pos, scheme_len, &mut no_at_end);
            let raw_url = &s[pos..pos + rel_end];
            // `scan_url_end` already stopped on closing brackets/quotes except inside `[redacted]`.
            let trimmed_url = raw_url.trim_end_matches([',', ';', '.', ':', '!', '?']);
            out.push_str(&redact_display_url(trimmed_url));
            out.push_str(&raw_url[trimmed_url.len()..]);
            pos += rel_end;
            continue;
        }
        let delim = |b: u8| b"=:()[]{}\"',;&?#<>".contains(&b);
        if delim(bytes[pos]) {
            out.push(bytes[pos] as char);
            pos += 1;
            continue;
        }
        let key_end = pos + bytes[pos..].iter().take_while(|&&b| !delim(b)).count();
        let after_k = &bytes[key_end..];
        let sep = key_end + after_k.iter().take_while(|&&b| b"\"'".contains(&b)).count();
        let key = &s[pos..key_end];
        let q = pos > 0 && b"?&#".contains(&bytes[pos - 1]) && bytes.get(sep) == Some(&b'=');
        let sens = SENSITIVE_KEYS.split(',').any(|c| eq_key(key, c))
            || (q && key.eq_ignore_ascii_case("code"));
        if bytes.get(sep).is_some_and(|b| b":=".contains(b)) && sens {
            let is_hdr = eq_key(key, "authorization") || eq_key(key, "proxyauthorization");
            out.push_str(&s[pos..=sep]);
            let val_start = sep + 1;
            if val_start == bytes.len() {
                redact_next = if is_hdr { 3 } else { 1 };
                break;
            }
            if matches!(bytes[val_start], b'"' | b'\'') {
                (pos, redact_next, open_quote) =
                    redact_quoted_value(text, base, s, val_start, is_hdr, dq, out);
            } else {
                (pos, redact_next) = redact_unquoted_value(s, val_start, is_hdr, out);
            }
            continue;
        }
        out.push_str(key);
        if key_end == bytes.len() && matches!(auth_scheme(key), 1 | 2) {
            redact_next = auth_scheme(key);
        }
        pos = key_end;
    }
    (redact_next, open_quote)
}

fn find_unescaped_quote_bytes(b: &[u8], quote: u8) -> Option<usize> {
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1 + usize::from(b[i + 1].is_ascii());
        } else if b[i] == quote {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

pub(super) fn find_unescaped_quote(s: &str, quote: u8) -> Option<usize> {
    find_unescaped_quote_bytes(s.as_bytes(), quote)
}

fn redact_quoted_value(
    text: &str,
    base: usize,
    s: &str,
    i: usize,
    hdr: bool,
    dq: &mut DqState,
    out: &mut String,
) -> (usize, u8, Option<u8>) {
    let quote = s.as_bytes()[i];
    out.push(quote as char);
    let abs_i = base + i;
    dq.step_to(text.as_bytes(), abs_i);
    if quote == b'\''
        && let Some(abs_lim) = dq.limit_for(abs_i)
    {
        if let Some(rel) = find_unescaped_quote(&text[abs_i + 1..abs_lim], quote) {
            if i + 1 + rel < s.len() {
                out.extend([if rel > 0 { "[redacted]" } else { "" }, &s[i..=i]]);
                let next = i + 2 + rel;
                dq.skip_to(base + next);
                return (next, 0, None);
            }
            let after = &s[i + 1..];
            out.push_str(if after.is_empty() { "" } else { "[redacted]" });
            return (s.len(), auth_next(hdr, auth_scheme(after)), Some(quote));
        }
        let rel_lim = abs_lim.min(base + s.len()) - base;
        let (end, _) = redact_unquoted_value(&s[..rel_lim], i + 1, hdr, out);
        return (end, 0, None);
    }
    let after = &s[i + 1..];
    if let Some(rel) = find_unescaped_quote(after, quote) {
        out.extend([if rel > 0 { "[redacted]" } else { "" }, &s[i..=i]]);
        let next = i + 2 + rel;
        dq.skip_to(base + next);
        (next, 0, None)
    } else {
        out.push_str(if after.is_empty() { "" } else { "[redacted]" });
        (s.len(), auth_next(hdr, auth_scheme(after)), Some(quote))
    }
}

fn redact_unquoted_value(s: &str, vs: usize, hdr: bool, out: &mut String) -> (usize, u8) {
    let bytes = s.as_bytes();
    let mut end = vs + usize::from(s[vs..].starts_with("[redacted]")) * 10;
    let tail = &bytes[end..];
    end += tail.iter().take_while(|b| !b",;&)]}>".contains(b)).count();
    let raw = &s[vs..end];
    let done = |a: &str| a.trim_end_matches(TOKEN_TRAIL).is_empty();
    if raw.strip_prefix("[redacted]").is_some_and(done) {
        out.push_str(raw);
        return (end, 0);
    }
    let mut tr = raw.trim_end_matches(TOKEN_TRAIL);
    if tr.len() < raw.len()
        && !tr
            .as_bytes()
            .iter()
            .rev()
            .take_while(|&&c| c == b'\\')
            .count()
            .is_multiple_of(2)
    {
        tr = &tr[..tr.len() - 1];
    }
    out.extend([
        if tr.is_empty() { "" } else { "[redacted]" },
        &raw[tr.len()..],
    ]);
    let cont = if vs + tr.len() == bytes.len() {
        auth_next(hdr, auth_scheme(tr))
    } else {
        0
    };
    (end, cont)
}
