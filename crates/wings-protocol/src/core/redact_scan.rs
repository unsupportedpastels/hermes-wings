//! Single-pass URL-parameter and JSON-string-bounded key/value credential scanners.
use super::{
    ASSIGN_KEYS, BASE_AUTH, EXTRA_AUTH, HEADERS, REDACTED, Sink, URL_PARAMS, ci, cw, find_q,
    is_bare_stop, is_hs, is_red, scan_stop, step_bs, uquote, wb, we,
};

fn is_sens_param(raw: &[u8]) -> bool {
    let Ok(mut dec) = std::str::from_utf8(raw).map(str::to_owned) else {
        return false;
    };
    for _ in 0..2 {
        let plus = dec.replace('+', " ");
        let (pb, mut out, mut i, mut ok) = (plus.as_bytes(), Vec::new(), 0, true);
        let h = |k| pb.get(k).and_then(|&c| (c as char).to_digit(16));
        while i < pb.len() && ok {
            if pb[i] != b'%' {
                out.push(pb[i]);
                i += 1;
            } else if let (Some(a), Some(c)) = (h(i + 1), h(i + 2)) {
                out.push(((a << 4) | c) as u8);
                i += 3;
            } else {
                ok = false;
            }
        }
        let Some(next) = ok
            .then(|| String::from_utf8(out).ok())
            .flatten()
            .filter(|n| n != &dec)
        else {
            break;
        };
        dec = next;
    }
    let it = dec.bytes().filter(u8::is_ascii_alphanumeric);
    let canon: String = it.map(|c| (c as char).to_ascii_lowercase()).collect();
    URL_PARAMS.split(',').any(|p| p == canon)
}

fn enc(b: &[u8], pos: usize, ts: &[&[u8]]) -> Option<usize> {
    let dbl = usize::from(b.get(pos + 1..pos + 3) == Some(b"25"));
    let off = (b.get(pos) == Some(&b'%')).then_some(pos + 1 + dbl * 2)?;
    let pair = b.get(off..off + 2)?;
    ts.iter()
        .any(|s| pair.eq_ignore_ascii_case(s))
        .then_some(off + 2)
}

pub(super) fn scan_url_params(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    scan_url_params_with(b, sink, None)
}

#[cfg(test)]
pub(super) fn url_param_scan_steps(text: &str) -> (bool, usize) {
    let mut steps = 0;
    let matched =
        scan_url_params_with(text.as_bytes(), &mut Sink(None), Some(&mut steps)).is_none();
    (matched, steps)
}

fn scan_url_params_with(
    b: &[u8],
    sink: &mut Sink<'_>,
    mut steps: Option<&mut usize>,
) -> Option<()> {
    const SEPS: &[&[u8]] = &[b"3f", b"23", b"26", b"3b"];
    let estop = |c: u8| c.is_ascii_whitespace() || b"\"'<>)]}".contains(&c);
    let rstop = |c: u8| estop(c) || b"?#&;".contains(&c);
    let eq_at = |p| {
        (b.get(p) == Some(&b'='))
            .then_some(p + 1)
            .or_else(|| enc(b, p, &[b"3d"]))
    };
    let mut i = 0;
    while i < b.len() {
        let mut hit = None;
        if b"?#&;".contains(&b[i]) {
            let ks = i + 1;
            let ke = ks
                + cw(b, ks, |c| {
                    c.is_ascii_alphanumeric() || b"_.~+%-".contains(&c)
                });
            if ke > ks && b.get(ke) == Some(&b'=') {
                let vs = ke + 1;
                let off = vs + usize::from(ci(b, vs, REDACTED.as_bytes())) * REDACTED.len();
                let ve = scan_stop(b, off, rstop);
                let ok = !is_red(&b[vs..ve]) && is_sens_param(&b[ks..ke]);
                hit = ok.then_some((vs, ve));
            }
        }
        if hit.is_none()
            && let Some(ks) = enc(b, i, SEPS)
        {
            let (mut ke, lim) = (ks, (ks + 160).min(b.len()));
            while ke < lim && !rstop(b[ke]) && enc(b, ke, SEPS).is_none() && eq_at(ke).is_none() {
                if let Some(st) = steps.as_deref_mut() {
                    *st += 1;
                }
                ke += 1;
            }
            if ke > ks
                && let Some(vs) = eq_at(ke)
            {
                let mut ve = vs + usize::from(ci(b, vs, REDACTED.as_bytes())) * REDACTED.len();
                while ve < b.len() && !rstop(b[ve]) && enc(b, ve, SEPS).is_none() {
                    if let Some(st) = steps.as_deref_mut() {
                        *st += 1;
                    }
                    let Some(n) = step_bs(b, ve) else { break };
                    ve = n;
                }
                let (eq, val) = (&b[ke..vs], &b[vs..ve]);
                let p = &eq[..eq.len().saturating_sub(2)];
                let st = p.len() + 2;
                let star = val.len() == st * 3
                    && val
                        .chunks_exact(st)
                        .all(|c| c.starts_with(p) && &c[p.len()..] == b"2A");
                let masked = is_red(val) || (eq == b"=" && val == b"***") || (eq != b"=" && star);
                hit = (!masked && is_sens_param(&b[ks..ke])).then_some((vs, ve));
            }
        }
        if let Some((vs, ve)) = hit {
            sink.push(vs, ve)?;
            i = ve;
        } else {
            i += 1;
        }
    }
    Some(())
}

fn is_q_red(b: &[u8], pos: usize, q: u8) -> bool {
    let e = pos + 1 + REDACTED.len();
    b.get(pos + 1..e).is_some_and(is_red) && b.get(e) == Some(&q)
}

fn q_span(b: &[u8], pos: usize, q: u8, lim: usize, miss: &mut [bool; 2]) -> (usize, usize, bool) {
    let slot = &mut miss[usize::from(q == b'\'')];
    let bounded = lim < b.len();
    if bounded || !*slot {
        if let Some(c) = find_q(&b[..lim], pos + 1, q) {
            return (pos + 1, c, true);
        }
        if !bounded {
            *slot = true;
        }
    }
    let s = pos + 1;
    let off = (s + usize::from(ci(b, s, REDACTED.as_bytes())) * REDACTED.len()).min(lim);
    (s, scan_stop(&b[..lim], off, is_bare_stop), false)
}

fn is_lit_exempt(b: &[u8], pos: usize) -> bool {
    let kc = |c: u8| c.is_ascii_alphanumeric() || b"_.-".contains(&c);
    let lits = [b"undefined".as_slice(), b"null", b"true", b"false"];
    lits.into_iter().filter(|l| ci(b, pos, l)).any(|lit| {
        let e = pos + lit.len();
        let j = e + cw(b, e, is_hs);
        let id = j > e
            && b.get(j)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_');
        let k = j + 1 + cw(b, j + 1, kc);
        let col = b.get(k) == Some(&b':') && b.get(k + 1).is_some_and(|&c| is_hs(c));
        let kv = id && (col || b.get(k + cw(b, k, is_hs)) == Some(&b'='));
        e == b.len() || b"\r\n,}]\"';".contains(&b[e]) || kv
    })
}

fn is_bare_red(b: &[u8], p: usize) -> bool {
    b.get(p..p + REDACTED.len()).is_some_and(is_red)
        && b.get(p + REDACTED.len()).is_none_or(|&c| is_bare_stop(c))
}

fn auth_item_end(b: &[u8], mut i: usize, lim: usize, miss: &mut [bool; 2]) -> usize {
    let bounded = lim < b.len();
    while i < lim && !is_bare_stop(b[i]) {
        if b[i] == b'='
            && i + 1 < lim
            && let Some(q) = uquote(b, i + 1)
        {
            let slot = &mut miss[usize::from(q == b'\'')];
            if bounded || !*slot {
                if let Some(c) = find_q(&b[..lim], i + 2, q) {
                    i = c + 1;
                    continue;
                }
                if !bounded {
                    *slot = true;
                }
            }
            i += 2;
        } else {
            let Some(n) = step_bs(&b[..lim], i) else {
                break;
            };
            i = n;
        }
    }
    i
}

fn auth_val_end(b: &[u8], start: usize, lim: usize, miss: &mut [bool; 2]) -> usize {
    let mut end = auth_item_end(b, start, lim, miss);
    while b[start..end].contains(&b'=') && b.get(end).is_some_and(|c| b",;".contains(c)) {
        let nx = end + 1 + cw(b, end + 1, is_hs);
        let ie = (nx < lim)
            .then(|| b.get(nx).filter(|c| c.is_ascii_alphabetic()))
            .flatten()
            .map(|_| auth_item_end(b, nx, lim, miss));
        match ie.filter(|&e| b[nx..e].contains(&b'=')) {
            Some(e) => end = e,
            None => break,
        }
    }
    end
}

fn try_kv(
    b: &[u8],
    (i, oq, ke): (usize, bool, usize),
    hdr: Option<bool>,
    dq_end: Option<usize>,
    st: (&mut [bool; 2], &mut Sink<'_>),
) -> Option<Option<(usize, bool)>> {
    let (miss, sink) = st;
    let aq = uquote(b, ke).is_some();
    let sep = ke + usize::from(aq) + cw(b, ke + usize::from(aq), is_hs);
    if !b.get(sep).is_some_and(|c| b":=".contains(c)) {
        return Some(None);
    }
    let val = sep + 1 + cw(b, sep + 1, is_hs);
    if let Some(q) = uquote(b, val) {
        if is_q_red(b, val, q) {
            return Some(None);
        }
        let lim = dq_end.filter(|&e| val < e && q != b'"').unwrap_or(b.len());
        let (s, e, closed) = q_span(b, val, q, lim, miss);
        sink.push(s, e)?;
        return Some(Some((e, closed)));
    }
    if oq || aq || !wb(b, i) || !we(b, ke) {
        return Some(None);
    }
    let skip = |v| v + usize::from(ci(b, v, REDACTED.as_bytes())) * REDACTED.len();
    let Some(is_auth) = hdr else {
        let ok = b.get(val).is_some_and(|&c| !is_bare_stop(c))
            && !is_bare_red(b, val)
            && !is_lit_exempt(b, val);
        if ok {
            let e = scan_stop(b, skip(val), is_bare_stop);
            sink.push(val, e)?;
            return Some(Some((e, false)));
        }
        return Some(None);
    };
    let ex: &[&[u8]] = if sink.0.is_some() && is_auth {
        EXTRA_AUTH
    } else {
        &[]
    };
    let v = BASE_AUTH
        .iter()
        .chain(ex)
        .find_map(|&s| {
            let se = val + s.len();
            (ci(b, val, s) && b.get(se).is_some_and(|&c| is_hs(c))).then(|| se + cw(b, se, is_hs))
        })
        .unwrap_or(val);
    if v != val
        && let Some(q) = uquote(b, v)
    {
        let lim = dq_end.filter(|&e| v < e && q != b'"').unwrap_or(b.len());
        let (s, e, closed) = if is_q_red(b, v, q) {
            (v, v, false)
        } else {
            q_span(b, v, q, lim, miss)
        };
        sink.push(s, e)?;
        return Some((s < e).then_some((e, closed)));
    }
    if b.get(v).is_some_and(|&c| !is_bare_stop(c)) && !is_bare_red(b, v) {
        let e = if is_auth && v != val {
            let lim = dq_end.filter(|&e| v < e).unwrap_or(b.len());
            auth_val_end(b, skip(v), lim, miss)
        } else {
            scan_stop(b, skip(v), is_bare_stop)
        };
        sink.push(v, e)?;
        return Some(Some((e, false)));
    }
    Some(None)
}

fn scan_cookie(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let cl = if ci(b, i, b"set-cookie") {
        10
    } else {
        usize::from(ci(b, i, b"cookie")) * 6
    };
    let ws = |c: u8| c.is_ascii_whitespace();
    let col = (cl > 0 && we(b, i + cl)).then(|| i + cl + cw(b, i + cl, ws))?;
    let j = (b.get(col) == Some(&b':')).then(|| col + 1 + cw(b, col + 1, ws))?;
    let cn = |c: u8| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c);
    let ne = j + cw(b, j, cn);
    let ok = !ci(b, j, REDACTED.as_bytes()) && ne > j && b.get(ne) == Some(&b'=');
    let ok = ok && b.get(ne + 1).is_some_and(|c| !b"\r\n}\"'".contains(c));
    let stop = |c: u8| ws(c) || b"}]\"'".contains(&c);
    let mut end = ok.then(|| scan_stop(b, j, stop))?;
    while end > j && b[end - 1] == b';' {
        let sp = end + cw(b, end, is_hs);
        let nx = b
            .get(sp)
            .is_some_and(|&c| !stop(c))
            .then(|| scan_stop(b, sp, stop));
        let Some(e) = nx.filter(|&e| b[sp..e].contains(&b'=')) else {
            break;
        };
        end = e;
    }
    Some((j, end))
}

pub(super) fn scan_kv(b: &[u8], sink: &mut Sink<'_>) -> Option<()> {
    let (mut miss, mut dq_end, mut i) = ([false; 2], None, 0);
    let advance = |i: &mut usize, dq: &mut Option<usize>, (e, closed): (usize, bool)| {
        *i = e + usize::from(closed);
        if dq.is_some_and(|d| *i > d) {
            *dq = None;
        }
    };
    while i < b.len() {
        if dq_end == Some(i) {
            dq_end = None;
            i += 1;
            continue;
        }
        if dq_end.is_none() && !miss[0] && uquote(b, i) == Some(b'"') {
            if let Some(end) = find_q(b, i + 1, b'"') {
                dq_end = Some(end);
            } else {
                miss[0] = true;
            }
        }
        let oq = uquote(b, i).is_some();
        let ks = i + usize::from(oq);
        if !oq
            && wb(b, i)
            && let Some((j, end)) = scan_cookie(b, i)
        {
            sink.push(j, end)?;
            advance(&mut i, &mut dq_end, (end, false));
            continue;
        }
        if let Some(h) = HEADERS.split(',').find(|h| ci(b, ks, h.as_bytes())) {
            let auth = h == "authorization" || h == "proxy-authorization";
            if let Some(res) = try_kv(
                b,
                (i, oq, ks + h.len()),
                Some(auth),
                dq_end,
                (&mut miss, sink),
            )? {
                advance(&mut i, &mut dq_end, res);
                continue;
            }
        }
        if wb(b, ks)
            && let Some(k) = ASSIGN_KEYS.split(',').find(|k| ci(b, ks, k.as_bytes()))
            && we(b, ks + k.len())
            && let Some(res) = try_kv(b, (i, oq, ks + k.len()), None, dq_end, (&mut miss, sink))?
        {
            advance(&mut i, &mut dq_end, res);
            continue;
        }
        i += 1;
    }
    Some(())
}
