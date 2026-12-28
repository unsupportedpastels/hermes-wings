//! Runtime credential redaction, linear-time credential-shape scrubbing, and
//! streaming text accumulation bounds.
use crate::api::Connection;
use crate::core::{Client, Row};
use crate::credentials::{normalize_base_url, runtime_headers, runtime_oauth};
use redact_scan::{scan_kv, scan_url_params};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

#[path = "redact_scan.rs"]
mod redact_scan;

const REDACTED: &str = "[redacted]";
const MIN_SECRET_CHARS: usize = 4;
/// Per-message/per-block cap for live `message.delta` and `reasoning.*` accumulation.
pub(in crate::core) const MAX_STREAM_TEXT_BYTES: usize = 16 * 1024 * 1024;
const URL_PARAMS: &str = "accesstoken,apikey,auth,authtoken,clientsecret,code,hermessession,\
idtoken,jwt,key,passwd,password,privatekey,refreshtoken,secret,secretkey,securitytoken,session,\
sessiontoken,sig,signature,ticket,token,usertoken,wsticket,xamzsecuritytoken,xamzsignature,\
xgoogsignature";
// Longest-first within shared prefixes so single-pass prefix matching stays exact.
const HEADERS: &str = "x-hermes-session-token,proxy-authorization,x-goog-api-key,x-access-token,\
authorization,x-auth-token,x-api-key,set-cookie,api-key,apikey,cookie";
const ASSIGN_KEYS: &str = "hermes_dashboard_session_token,hermes-session,refresh_token,\
client_secret,session_token,access_token,refreshtoken,clientsecret,sessiontoken,private_key,\
accesstoken,secret_key,passphrase,auth_token,privatekey,ws_ticket,secretkey,authtoken,id_token,\
password,wsticket,api_key,idtoken,apikey,passwd,secret,ticket,token";
const BASE_AUTH: &[&[u8]] = &[b"bearer", b"basic", b"digest"];
const EXTRA_AUTH: &[&[u8]] = &[
    b"token", b"apikey", b"api-key", b"oauth", b"dpop", b"hmac", b"hawk",
];
const STD_HDRS: &str =
    "content-type,accept,accept-language,accept-encoding,user-agent,host,connection";
// `prefix:kind[min]` (s=sk-, d=alnum-dash, u=word, a=alnum, U=upper/digit, x=xox, p=xapp, y=ya29, j=jwt).
const VENDORS: &str = "github_pat_:u10,ctx7sk-:d10,sk_live_:a10,sk_test_:a10,rk_live_:a10,\
GOCSPX-:d8,xapp-:p,ya29.:y,pypi-:d10,pplx-:a10,AIza:d30,AKIA:U16,1//0:d20,ghp_:a10,gho_:a10,\
ghu_:a10,ghs_:a10,ghr_:a10,npm_:a10,xai-:a30,gsk_:a10,ntn_:a10,xox:x8,eyJ:j,sk-:s,sk_:u10,\
AQ.:d40,hf_:a10,fw-:a30,fw_:a30,r8_:a10";

struct Sink<'a>(Option<&'a mut Vec<(usize, usize)>>);
impl Sink<'_> {
    fn push(&mut self, a: usize, b: usize) -> Option<()> {
        let v = self.0.as_deref_mut()?;
        (a < b).then(|| v.push((a, b)));
        Some(())
    }
}
impl Client {
    /// Returns `true` when `text` contains a credential shape (vendor token, bearer/basic, PEM
    /// private key, sensitive header/assignment, SSH password, sensitive URL param, or userinfo).
    pub fn has_credential_shape(text: &str) -> bool {
        let p = project_visible(text);
        !text.is_empty() && scan_all(p.as_ref().map_or(text, |x| &x.0), &mut Sink(None)).is_none()
    }
    /// Replaces credential-shaped substrings with `[redacted]` in linear time, preserving JSON quoting.
    pub fn redact_credential_shapes(text: &str) -> String {
        let (p, mut spans) = (project_visible(text), Vec::new());
        let _ = scan_all(
            p.as_ref().map_or(text, |x| &x.0),
            &mut Sink(Some(&mut spans)),
        );
        apply_spans(text, p.as_ref().map(|x| x.1.as_slice()), spans)
    }
    /// Replaces trimmed `secrets` (>= 4 bytes) with `[redacted]`, leftmost-longest.
    /// When `skip_placeholders` is `true`, existing `[redacted]` tokens are not rescanned.
    pub fn scrub_literals(text: &str, secrets: &[&str], skip_placeholders: bool) -> String {
        apply_spans(text, None, literal_spans(text, secrets, skip_placeholders))
    }
    /// Returns `true` for Unicode bidi, zero-width, and invisible format scalars.
    pub fn is_bidi_or_invisible(c: char) -> bool {
        let u = c as u32;
        (0x200B..=0x200F).contains(&u)
            || (0x202A..=0x202E).contains(&u)
            || (0x2060..=0x206F).contains(&u)
            || [0x00AD, 0x034F, 0x061C, 0x180E, 0xFEFF].contains(&u)
    }
    /// Returns `true` for those and every other character that shows nothing or only space: a
    /// name made of them looks empty, and one with them can look like another.
    pub fn is_blank_in_names(c: char) -> bool {
        let hidden = [
            0x115F..=0x1160,
            0x17B4..=0x17B5,
            0x180B..=0x180F,
            0x2800..=0x2800,
            0x3164..=0x3164,
            0xFE00..=0xFE0F,
            0xFFA0..=0xFFA0,
            0xFFF0..=0xFFFB,
            0x1D173..=0x1D17A,
            0xE0000..=0xE0FFF,
        ];
        Self::is_bidi_or_invisible(c)
            || c.is_whitespace()
            || c.is_control()
            || hidden.iter().any(|range| range.contains(&(c as u32)))
    }
    #[doc(hidden)]
    pub fn jwt_scan_bytes(text: &str) -> (bool, usize) {
        scan_vendors(text.as_bytes(), &mut Sink(None))
    }
}
fn project_visible(text: &str) -> Option<(String, Vec<usize>)> {
    let inv =
        |c: char| Client::is_bidi_or_invisible(c) || (c.is_control() && !"\r\n\t".contains(c));
    text.chars().any(inv).then(|| {
        let (mut clean, mut map) = (String::new(), Vec::new());
        for (idx, ch) in text.char_indices().filter(|(_, c)| !inv(*c)) {
            clean.push(ch);
            map.extend(idx..idx + ch.len_utf8());
        }
        (clean, map)
    })
}
fn has_min_chars(s: &str) -> bool {
    s.len() >= MIN_SECRET_CHARS && s.chars().nth(MIN_SECRET_CHARS - 1).is_some()
}
pub(in crate::core) fn scrub<'a>(
    conns: impl IntoIterator<Item = &'a Connection>,
    s: &str,
) -> String {
    if !has_min_chars(s) {
        return s.to_owned();
    }
    let proj = project_visible(s);
    let hay = proj.as_ref().map_or(s, |x| x.0.as_str());
    let (mut secs, mut seen) = (Vec::new(), HashSet::new());
    let mut add = |raw: &str| {
        let t = raw.trim();
        let ok = has_min_chars(t) && (s.contains(t) || hay.contains(t));
        ok.then(|| secs.push(t.to_owned()));
    };
    for c in conns {
        add(&c.token);
        if let Ok(parsed) = url::Url::parse(&c.url)
            && let Some(pw) = parsed.password()
        {
            add(pw);
        }
        let base = normalize_base_url(&c.url);
        if !base.is_empty() && seen.insert(base.clone()) {
            if let Some(o) = runtime_oauth(&base) {
                add(&o.access_token);
                add(&o.refresh_token);
            }
            for (k, v) in runtime_headers(&base) {
                let std = STD_HDRS
                    .split(',')
                    .any(|h| k.trim().eq_ignore_ascii_case(h));
                (!std).then(|| add(&v));
            }
        }
    }
    let refs: Vec<&str> = secs.iter().map(String::as_str).collect();
    let first = Client::scrub_literals(s, &refs, false);
    let after = match (!refs.is_empty())
        .then(|| project_visible(&first))
        .flatten()
    {
        Some((cl, mp)) => apply_spans(&first, Some(&mp), literal_spans(&cl, &refs, true)),
        None => first,
    };
    Client::redact_credential_shapes(&after)
}
#[cfg(test)]
fn scrub_list(s: &str, secrets: Vec<String>) -> String {
    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    Client::scrub_literals(s, &refs, false)
}
fn literal_spans(text: &str, secrets: &[&str], skip_ph: bool) -> Vec<(usize, usize)> {
    const N: usize = MIN_SECRET_CHARS;
    let it = secrets.iter().map(|s| s.trim()).filter(|s| s.len() >= N);
    let mut ks: Vec<&str> = it.collect();
    if text.len() < N || ks.is_empty() {
        return Vec::new();
    }
    ks.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    ks.dedup();
    let mut map: HashMap<&[u8], Vec<&str>> = HashMap::new();
    for s in ks {
        map.entry(&s.as_bytes()[..N]).or_default().push(s);
    }
    let (b, mut spans, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i + N <= b.len() {
        let cs = map.get(&b[i..i + N]);
        let hit = cs.and_then(|v| v.iter().find(|c| b[i..].starts_with(c.as_bytes())));
        let ph = skip_ph && b[i..].starts_with(REDACTED.as_bytes());
        if ph && hit.is_none_or(|h| h.len() <= REDACTED.len()) {
            i += REDACTED.len();
        } else if let Some(h) = hit {
            spans.push((i, i + h.len()));
            i += h.len();
        } else {
            i += 1;
        }
    }
    spans
}
fn apply_spans(orig: &str, map: Option<&[usize]>, mut spans: Vec<(usize, usize)>) -> String {
    spans.retain(|&(s, e)| s < e);
    if spans.is_empty() {
        return orig.to_owned();
    }
    spans.sort_unstable_by_key(|&(s, e)| (s, Reverse(e)));
    let (mut out, mut cur, mut i) = (String::with_capacity(orig.len()), 0, 0);
    while i < spans.len() {
        let (cs, mut ce) = spans[i];
        i += 1;
        while i < spans.len() && spans[i].0 < ce {
            (ce, i) = (ce.max(spans[i].1), i + 1);
        }
        let (os, oe) = map.map_or((cs, ce), |m| (m[cs], m[ce - 1] + 1));
        if os >= cur {
            out.extend([&orig[cur..os], REDACTED]);
            cur = oe;
        }
    }
    out.push_str(&orig[cur..]);
    out
}
fn scan_all(t: &str, s: &mut Sink<'_>) -> Option<()> {
    let b = t.as_bytes();
    let run = |c: bool, f: fn(&[u8], &mut Sink<'_>) -> Option<()>, s: &mut Sink<'_>| {
        if c { f(b, s) } else { Some(()) }
    };
    run(t.contains("-----"), scan_pem, s)?;
    run(t.contains("://"), scan_userinfo, s)?;
    run(t.contains('@'), scan_ssh, s)?;
    run(t.contains(['=', '%']), scan_url_params, s)?;
    run(t.contains([':', '=']), scan_kv, s)?;
    scan_bearer(b, s)?;
    (!scan_vendors(b, s).0).then_some(())
}
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn is_hs(b: u8) -> bool {
    b == b' ' || b == b'\t'
}
fn is_ad(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}
fn is_bare_stop(b: u8) -> bool {
    b.is_ascii_whitespace() || b",}]\"';&".contains(&b)
}
fn ci(b: &[u8], pos: usize, needle: &[u8]) -> bool {
    let sl = b.get(pos..pos + needle.len());
    sl.is_some_and(|s| s.eq_ignore_ascii_case(needle))
}
fn is_red(s: &[u8]) -> bool {
    s.eq_ignore_ascii_case(REDACTED.as_bytes())
}
fn wb(b: &[u8], p: usize) -> bool {
    p == 0 || !is_word(b[p - 1])
}
fn we(b: &[u8], e: usize) -> bool {
    e >= b.len() || !is_word(b[e])
}
fn cw(b: &[u8], s: usize, p: impl Fn(u8) -> bool) -> usize {
    b.get(s..)
        .map_or(0, |x| x.iter().take_while(|&&c| p(c)).count())
}
fn uquote(b: &[u8], p: usize) -> Option<u8> {
    let &q = b.get(p).filter(|c| b"\"'".contains(c))?;
    let bs = b[..p].iter().rev().take_while(|&&c| c == b'\\').count();
    (bs % 2 == 0).then_some(q)
}
fn step_bs(b: &[u8], i: usize) -> Option<usize> {
    if b[i] != b'\\' {
        return Some(i + 1);
    }
    let c = b.get(i + 1).filter(|c| !b"\"'".contains(c))?;
    Some(i + 1 + usize::from(c.is_ascii()))
}
fn scan_stop(b: &[u8], mut i: usize, stop: impl Fn(u8) -> bool) -> usize {
    while i < b.len() && !stop(b[i]) {
        let Some(n) = step_bs(b, i) else { break };
        i = n;
    }
    i
}
fn find_q(b: &[u8], mut i: usize, q: u8) -> Option<usize> {
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            i += 1 + usize::from(b[i + 1].is_ascii());
        } else if b[i] == q {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}
fn pem_marker(b: &[u8], pos: usize, kind: &[u8]) -> Option<usize> {
    let s = ci(b, pos, kind).then_some(pos + kind.len())?;
    for i in s..(s + 40).min(b.len()) {
        if !(b[i].is_ascii_alphanumeric() || b" -".contains(&b[i])) {
            break;
        }
        let e = i + 11 + usize::from(ci(b, i + 11, b" block")) * 6;
        if ci(b, i, b"private key") && b.get(e..e + 5) == Some(b"-----") {
            return Some(e + 5);
        }
    }
    None
}
fn scan_pem(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    let mut i = 0;
    while i + 26 <= b.len() {
        let be = (b[i] == b'-')
            .then(|| pem_marker(b, i, b"-----begin "))
            .flatten();
        let Some(mut j) = be else {
            i += 1;
            continue;
        };
        let mut end = None;
        while j < b.len() && !b"\"'".contains(&b[j]) {
            if b[j] == b'-'
                && let Some(e) = pem_marker(b, j, b"-----end ")
            {
                end = Some(e);
                break;
            }
            let Some(n) = step_bs(b, j) else { break };
            j = n;
        }
        let se = end.unwrap_or(j);
        sink.push(i, se)?;
        i = se;
    }
    Some(())
}
fn scan_userinfo(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    const SCH: &[&[u8]] = &[
        b"https://",
        b"http://",
        b"wss://",
        b"ws://",
        b"ftp://",
        b"ftps://",
        b"postgres://",
        b"postgresql://",
        b"mysql://",
        b"mariadb://",
        b"redis://",
        b"rediss://",
        b"mongodb+srv://",
        b"mongodb://",
        b"amqp://",
        b"amqps://",
        b"ldap://",
        b"ldaps://",
        b"ssh://",
        b"sftp://",
        b"socks5://",
        b"socks5h://",
    ];
    let mut i = 0;
    while i < b.len() {
        let m = SCH.iter().find_map(|s| ci(b, i, s).then_some(i + s.len()));
        let Some(st) = m else {
            i += 1;
            continue;
        };
        let u_stop = |c: u8| c.is_ascii_whitespace() || b"/:@\"'<>".contains(&c);
        let p_stop = |c: u8| c.is_ascii_whitespace() || b"/@\"'<>".contains(&c);
        let j = scan_stop(b, st, u_stop);
        if j >= st && b.get(j) == Some(&b':') {
            let k = scan_stop(b, j + 1, p_stop);
            if k > j + 1 && b.get(k) == Some(&b'@') && !is_red(&b[j + 1..k]) {
                sink.push(j + 1, k)?;
            }
            i = k;
        } else {
            i = st;
        }
    }
    Some(())
}
fn scan_ssh(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    let (text, mut i) = (std::str::from_utf8(b).ok()?, 0);
    let sep = |c: u8| c.is_ascii_whitespace() || b"\"',{}[]".contains(&c);
    while i < b.len() {
        i += cw(b, i, sep);
        let ts = i;
        i += cw(b, i, |c| !sep(c));
        let tok = &text[ts..i];
        let Some(at) = tok.find('@').filter(|&a| a > 0) else {
            continue;
        };
        let after = &tok[at + 1..];
        let col = after.find(':').filter(|&c| c > 0);
        let Some(col) = col.filter(|&c| !after[..c].contains('@')) else {
            continue;
        };
        let off = ts + at + 1 + col + 1;
        let end = scan_stop(&b[..i], off, |c| c == b':');
        let pass = &b[off..end];
        let d = pass.iter().take_while(|&&c| c.is_ascii_digit()).count();
        let port = d > 0 && (d == pass.len() || !is_word(pass[d]));
        if !pass.is_empty() && !ci(pass, 0, REDACTED.as_bytes()) && !port {
            sink.push(off, end)?;
        }
    }
    Some(())
}
fn scan_bearer(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    const EXCL: &str = "realm=,scope=,error=,error_description=,error_uri=";
    let tc = |c: u8| c.is_ascii_alphanumeric() || b"._~+/=-".contains(&c);
    let mut i = 0;
    while i < b.len() {
        let l = (wb(b, i) && ci(b, i, b"bearer"))
            .then_some(6)
            .or_else(|| (wb(b, i) && ci(b, i, b"basic")).then_some(5))
            .unwrap_or(0);
        if l == 0 {
            i += 1;
            continue;
        }
        let j = i + l + cw(b, i + l, |c| c.is_ascii_whitespace());
        let ok = j > i + l && !ci(b, j, REDACTED.as_bytes());
        let ok = ok && !EXCL.split(',').any(|e| ci(b, j, e.as_bytes()));
        let n = if ok { cw(b, j, tc) } else { 0 };
        if n >= 8 {
            sink.push(j, j + n)?;
        }
        i = j + usize::from(n >= 8) * n;
    }
    Some(())
}
fn match_vendor(b: &[u8], p: usize, sp: &str, det: bool, j: &mut (usize, usize)) -> Option<usize> {
    let (jf, js) = j;
    let min: usize = sp[1..].parse().unwrap_or(0);
    let ok = |s: usize, n: usize, m: usize| (n >= m).then_some(s + n);
    let hd = |c: u8| c.is_ascii_alphanumeric() || c == b'-';
    match *sp.as_bytes().first()? {
        b's' if b.get(p).is_some_and(|&c| is_ad(c)) => {
            let (mut i, mut u) = (p + 1, 0);
            while i < b.len() && (!det || u < 9) {
                let dot = b[i] == b'.' && b.get(i + 1).is_some_and(|&c| is_ad(c));
                if dot || is_ad(b[i]) {
                    i += 1 + usize::from(dot);
                    u += 1;
                } else {
                    break;
                }
            }
            (u >= 9).then_some(i)
        }
        b'd' => ok(p, cw(b, p, is_ad), min),
        b'u' => ok(p, cw(b, p, is_word), min),
        b'a' => ok(p, cw(b, p, |c| c.is_ascii_alphanumeric()), min),
        b'U' => ok(p, cw(b, p, |c| matches!(c, b'A'..=b'Z' | b'0'..=b'9')), min),
        b'x' if b.get(p).is_some_and(|c| b"abcdeprs".contains(c))
            && b.get(p + 1) == Some(&b'-') =>
        {
            // The session cookie (`xoxd-`) is URL-encoded base64.
            let cookie = b[p] == b'd';
            let val = |c: u8| hd(c) || (cookie && b"%+/=".contains(&c));
            ok(p + 2, cw(b, p + 2, val), min)
        }
        b'p' => {
            let q = p + cw(b, p, |c| c.is_ascii_digit());
            (q > p && b.get(q) == Some(&b'-'))
                .then(|| ok(q + 1, cw(b, q + 1, hd), 10))
                .flatten()
        }
        b'y' => {
            let sub = b.get(p).is_some_and(u8::is_ascii_lowercase) && b.get(p + 1) == Some(&b'.');
            let o = p + usize::from(sub) * 2;
            ok(o, cw(b, o, is_ad), 20)
        }
        b'j' if p > *jf => {
            let (h, jc) = (cw(b, p, is_ad), |c: u8| is_ad(c) || c == b'=');
            let e = p + h;
            *js += h;
            if h >= 10 && b.get(e) == Some(&b'.') {
                let p2 = cw(b, e + 1, jc);
                *js += p2;
                let full = e + 1 + p2;
                if p2 >= 4 {
                    let p3 = if b.get(full) == Some(&b'.') {
                        cw(b, full + 1, jc)
                    } else {
                        0
                    };
                    return Some(full + usize::from(p3 > 0) * (1 + p3));
                }
            }
            *jf = e;
            None
        }
        _ => None,
    }
}
fn scan_vendors(b: &[u8], sink: &mut Sink<'_>) -> (bool, usize) {
    let (mut j, mut i, det) = ((0, 0), 0, sink.0.is_none());
    while i < b.len() {
        let hit = if wb(b, i) && b"gcsrxypA1nehfG".contains(&b[i]) {
            VENDORS.split(',').find_map(|r| {
                let (pfx, sp) = r.split_once(':')?;
                b[i..]
                    .starts_with(pfx.as_bytes())
                    .then(|| match_vendor(b, i + pfx.len(), sp, det, &mut j))
                    .flatten()
            })
        } else {
            None
        };
        if let Some(e) = hit {
            if sink.push(i, e).is_none() {
                return (true, j.1);
            }
            i = e;
        } else {
            i += 1;
        }
    }
    (false, j.1)
}
pub(in crate::core) fn cap_delta(existing_len: usize, delta: &str) -> Option<&str> {
    cap_delta_with(existing_len, delta, MAX_STREAM_TEXT_BYTES)
}
fn cap_delta_with(existing: usize, delta: &str, cap: usize) -> Option<&str> {
    let rem = cap.saturating_sub(existing);
    let end = if delta.len() <= rem {
        delta.len()
    } else {
        delta.floor_char_boundary(rem)
    };
    (end > 0).then_some(&delta[..end])
}
pub(in crate::core) fn append_reasoning(
    row: &mut Row,
    d: &str,
    rep: bool,
    t: Option<Instant>,
) -> bool {
    let tail = cap_delta(if rep { 0 } else { row.text.len() }, d).unwrap_or("");
    if !rep && tail.is_empty() && row.streaming {
        return false;
    }
    if rep {
        row.text.clear();
    }
    row.streaming = true;
    if let Some(s) = t {
        row.duration_ms = Some(s.elapsed().as_millis() as u64);
    }
    row.text.push_str(tail);
    true
}
#[cfg(test)]
#[path = "redact_scan_tests.rs"]
mod redact_scan_tests;
#[cfg(test)]
#[path = "redact_tests.rs"]
mod redact_tests;
