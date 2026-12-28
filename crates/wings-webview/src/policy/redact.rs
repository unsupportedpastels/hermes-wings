use super::navigation::strip_capability_param;
use super::scheme::{PREVIEW_SCHEME, preview_token};

/// Allowlisted schemes printed verbatim in `BROWSER_CHECK_TRACE` output.
const ALLOWED_TRACE_SCHEMES: &[&str] = &[
    PREVIEW_SCHEME,
    "file",
    "http",
    "https",
    "data",
    "blob",
    "about",
    "mailto",
    "javascript",
];

/// RFC 3986 §3.1: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`.
fn is_rfc3986_scheme(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_valid_trace_port(port: &str) -> bool {
    (1..=5).contains(&port.len())
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

/// True when a DNS label looks like an 8+ character hex or base64/token
/// identifier that should not be printed verbatim in diagnostic traces.
fn is_secret_like_label(raw: &str) -> bool {
    let len = raw.len();
    if len < 8 {
        return false;
    }
    if raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let has_digit = raw.bytes().any(|b| b.is_ascii_digit());
    let has_upper = raw.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = raw.bytes().any(|b| b.is_ascii_lowercase());
    let has_dash = raw.bytes().any(|b| b == b'-');
    has_digit || (has_upper && has_lower) || (has_dash && len >= 16) || len >= 20
}

/// Validates and redacts an `http://` or `https://` authority component.
/// Returns `None` if malformed (caller emits `<opaque:N>`).
fn redact_http_authority(auth: &str) -> Option<String> {
    if auth.is_empty()
        || !auth.is_ascii()
        || auth
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b < 0x20 || b == 0x7f)
    {
        return None;
    }
    let host_port = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth);
    if host_port.is_empty() {
        return None;
    }
    if let Some(rest) = host_port.strip_prefix('[') {
        let (ipv6_raw, after) = rest.split_once(']')?;
        let ipv6: std::net::Ipv6Addr = ipv6_raw.parse().ok()?;
        return if after.is_empty() {
            Some(format!("[{ipv6}]"))
        } else if let Some(port) = after.strip_prefix(':') {
            if is_valid_trace_port(port) {
                Some(format!("[{ipv6}]:{port}"))
            } else {
                None
            }
        } else {
            None
        };
    }
    if host_port.contains(['[', ']']) {
        return None;
    }
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') || !is_valid_trace_port(p) {
                return None;
            }
            (h, Some(p))
        }
        None => (host_port, None),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
    {
        return None;
    }
    let rendered_host = if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
        v4.to_string()
    } else {
        let mut labels = Vec::new();
        for label in host.split('.') {
            if label.is_empty() {
                return None;
            }
            if is_secret_like_label(label) {
                labels.push("<redacted>".to_string());
            } else {
                labels.push(label.to_ascii_lowercase());
            }
        }
        labels.join(".")
    };
    Some(match port {
        Some(p) => format!("{rendered_host}:{p}"),
        None => rendered_host,
    })
}

/// Redacts a URL for diagnostic `BROWSER_CHECK_TRACE` output so only an
/// allowlisted shape is ever emitted:
/// - Scheme is printed only if valid RFC 3986 syntax AND allowlisted
///   (`hermes-preview`, `file`, `http`, `https`, `data`, `blob`, `about`,
///   `mailto`, `javascript`); valid unknown schemes print `<scheme>:<redacted>`.
/// - For `http`/`https`, userinfo (with or without `@`) is never printed, and
///   every host label of 8+ hex or base64-like characters is replaced with
///   `<redacted>`, keeping only a validated numeric port.
/// - Path, query, and fragment never leak: only structural markers
///   (`<path:N[,empty][?q][#f]>`) are printed.
/// - Any malformed input becomes `<opaque:N>` (its byte length only).
pub fn redact_trace_url_with(url: &str, token_label: impl FnOnce(&str) -> String) -> String {
    let orig_len = url.len();
    let opaque = || format!("<opaque:{orig_len}>");
    if url.is_empty() || url == "about:blank" {
        return url.to_string();
    }
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return opaque();
    }
    let Some((scheme_raw, after_colon)) = url.split_once(':') else {
        return opaque();
    };
    if !is_rfc3986_scheme(scheme_raw) {
        return opaque();
    }
    let scheme_lc = scheme_raw.to_ascii_lowercase();
    if !ALLOWED_TRACE_SCHEMES.contains(&scheme_lc.as_str()) {
        return "<scheme>:<redacted>".into();
    }
    if matches!(
        scheme_lc.as_str(),
        "data" | "blob" | "about" | "mailto" | "javascript"
    ) {
        return format!("{scheme_lc}:<redacted>");
    }
    let Some(rest) = after_colon.strip_prefix("//") else {
        return opaque();
    };
    let shape = |path_and_more: &str| -> String {
        let (before_frag, has_frag) = match path_and_more.split_once('#') {
            Some((b, _)) => (b, true),
            None => (path_and_more, false),
        };
        let (path, has_query) = match before_frag.split_once('?') {
            Some((p, _)) => (p, true),
            None => (before_frag, false),
        };
        let has_empty_seg = path.contains("//") || path.contains("\\\\");
        let segs = path.split(['/', '\\']).filter(|s| !s.is_empty()).count();
        let prefix = if path.starts_with('/') {
            "/<path:"
        } else {
            "<path:"
        };
        let mut out = format!("{prefix}{segs}");
        if has_empty_seg {
            out.push_str(",empty");
        }
        if has_query {
            out.push_str("?q");
        }
        if has_frag {
            out.push_str("#f");
        }
        out.push('>');
        out
    };
    if scheme_lc == PREVIEW_SCHEME {
        let (auth, path_and_more) = match rest.find(['/', '?', '#', '\\', ';']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if auth.is_empty() || auth.bytes().any(|b| b.is_ascii_whitespace()) {
            return opaque();
        }
        let tok = token_label(auth);
        let tail = if path_and_more.is_empty() {
            String::new()
        } else {
            shape(path_and_more)
        };
        return format!("{PREVIEW_SCHEME}://{tok}{tail}");
    }
    if scheme_lc == "file" {
        return format!("file://{}", shape(rest));
    }
    // http / https
    let (auth, path_and_more) = match rest.find(['/', '?', '#', '\\', ';']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let Some(host) = redact_http_authority(auth) else {
        return opaque();
    };
    let tail = if path_and_more.is_empty() {
        String::new()
    } else {
        shape(path_and_more)
    };
    format!("{scheme_lc}://{host}{tail}")
}

/// Redacts a `?query#fragment` suffix for diagnostic trace output, keeping only
/// presence flags. Any input that does not parse as a `?query` and/or
/// `#fragment` suffix becomes `<opaque:N>`.
pub fn redact_trace_suffix(suffix: &str) -> String {
    if suffix.is_empty() {
        return String::new();
    }
    if suffix.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return format!("<opaque:{}>", suffix.len());
    }
    if let Some(rest) = suffix.strip_prefix('?') {
        return if rest.contains('#') {
            "?q#f".into()
        } else {
            "?q".into()
        };
    }
    if suffix.starts_with('#') {
        return "#f".into();
    }
    format!("<opaque:{}>", suffix.len())
}

/// Whether a page-initiated main-frame fragment navigation must be cancelled
/// because a host-initiated document load is in flight. On WKWebView, allowing
/// a same-document `#fragment` navigation while a `loadRequest:` is still
/// provisional cancels the pending host load silently without
/// `didFailProvisionalNavigation` (`r8diag1` TRACE lines 273-277).
pub fn fragment_conflicts_with_host_load(
    committed_url: &str,
    target_url: &str,
    target_is_main: Option<bool>,
    from_host: bool,
    host_load_in_flight: bool,
) -> bool {
    host_load_in_flight
        && !from_host
        && target_is_main == Some(true)
        && is_fragment_navigation(committed_url, target_url)
}

/// Whether an allowed navigation action records a document approval: a
/// `hermes-preview:` URL in the main frame. `target_frame_is_main` is `None`
/// when the action has no target frame (`_blank`, `window.open`): WebKit then
/// asks the UI delegate for a window, which is always denied
/// (Hermes Desktop (`window-open-policy.ts:46-58`)), so no document request, commit
/// or failure would ever clear the approval.
pub fn records_document_approval(url: &str, target_frame_is_main: Option<bool>) -> bool {
    target_frame_is_main == Some(true) && preview_token(url).is_some()
}

/// `a` and `b` name the same URL once their fragments are dropped.
pub fn same_url_without_fragment(a: &str, b: &str) -> bool {
    without_fragment(a) == without_fragment(b)
}

#[doc(hidden)]
pub fn without_fragment(url: &str) -> &str {
    url.split_once('#').map(|(u, _)| u).unwrap_or(url)
}

/// A same-document navigation: `target` differs from `current` only by its
/// fragment (ignoring any internal `_hcap` capability token).
pub fn is_fragment_navigation(current: &str, target: &str) -> bool {
    let c = strip_capability_param(current);
    let t = strip_capability_param(target);
    t.contains('#') && !c.is_empty() && without_fragment(&c) == without_fragment(&t)
}
