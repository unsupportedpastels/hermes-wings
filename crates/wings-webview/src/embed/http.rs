//! Pure HTTP/1.1 request-head parsing, Host/Origin/Fetch-Site guards,
//! canonical path confinement, MIME types, and CSP helpers for the Portal
//! loopback server (zero socket I/O).

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use sha2::{Digest, Sha256};

use super::server::read_regular_capped;
use super::{EmbedError, encode_base64_std};

const MAX_HEADER_COUNT: usize = 64;
pub(crate) const MAX_PROXY_REQUEST_HEADERS: usize = 16;
const MAX_HEADER_VALUE_LEN: usize = 1024;
pub(crate) const MAX_STATIC_FILE_BYTES: u64 = 64 * 1024 * 1024;
const RESERVED_PREFIX: &str = "/__wings_";
/// Exact HTTPS origins allowed in `connect-src` for Hermes Marketplace catalog
/// snapshots (`plugins.json` / `skills.json`) and the canonical
/// `hermes-agent.nousresearch.com` -> `nousresearch.github.io` 301 redirect.
const CATALOG_CONNECT_ORIGINS: &str =
    "https://nousresearch.github.io https://hermes-agent.nousresearch.com";

/// Parsed HTTP/1.x request line and lowercased header list.
pub(crate) struct ParsedRequest {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: Vec<(String, String)>,
}

/// Outcome of validating and splitting a raw HTTP request target.
pub(crate) enum PathDecision {
    Segments(Vec<String>),
    Forbidden,
    NotFound,
}

/// Verifies `.hermes-product` and `hermes-build.json` exist as regular files
/// inside `root`.
pub fn verify_webapp_markers(root: &Path) -> Result<(), EmbedError> {
    let product = root.join(".hermes-product");
    let build = root.join("hermes-build.json");
    let product_ok = fs::symlink_metadata(&product).is_ok_and(|m| m.is_file());
    let build_ok = fs::symlink_metadata(&build).is_ok_and(|m| m.is_file());
    if product_ok && build_ok {
        Ok(())
    } else {
        Err(EmbedError::MissingBuildMarkers(root.to_path_buf()))
    }
}

fn is_valid_csp_hash(hash: &str) -> bool {
    !hash.is_empty()
        && hash
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_' | b'='))
}

/// Builds the strict Content-Security-Policy header for `port` and an optional
/// base64-encoded SHA-256 hash of `index.html`'s inline pre-paint `<script>`.
pub fn build_csp_header(port: u16, prepaint_sha256: Option<&str>) -> String {
    let script_hash = match prepaint_sha256 {
        Some(hash) if is_valid_csp_hash(hash) => format!(" 'sha256-{hash}'"),
        _ => String::new(),
    };
    format!(
        "default-src 'none'; \
         script-src 'self' blob: 'wasm-unsafe-eval'{script_hash}; \
         script-src-attr 'none'; \
         style-src 'self' 'unsafe-inline'; \
         font-src 'self' data:; \
         connect-src 'self' ws://127.0.0.1:{port} data: blob: {CATALOG_CONNECT_ORIGINS}; \
         img-src 'self' data: blob: https: http:; \
         media-src 'self' data: blob: https: http:; \
         worker-src 'self' blob:; \
         frame-src 'self' blob: data:; \
         object-src 'none'; \
         base-uri 'none'; \
         form-action 'none'; \
         frame-ancestors 'none'"
    )
}

/// Computes the standard base64 SHA-256 digest of the first inline executable
/// `<script>` element in `html` (skipping tags with a `src` attribute or
/// non-classic-JS `type` such as `module` or `application/json`).
pub fn compute_inline_prepaint_hash(html: &str) -> Option<String> {
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let rel_open = find_ascii_case_insensitive(&bytes[cursor..], b"<script")?;
        let tag_start = cursor + rel_open;
        let after_name = tag_start + 7;
        if let Some(&next) = bytes.get(after_name)
            && !(next.is_ascii_whitespace() || next == b'>' || next == b'/')
        {
            cursor = after_name;
            continue;
        }
        let open_end = tag_start + bytes[tag_start..].iter().position(|&b| b == b'>')?;
        let open_tag = &html[tag_start..=open_end];
        let content_start = open_end + 1;
        let rel_close = find_ascii_case_insensitive(&bytes[content_start..], b"</script")?;
        let content_end = content_start + rel_close;
        if !script_tag_is_external_or_non_classic(open_tag) {
            let digest = Sha256::digest(&bytes[content_start..content_end]);
            return Some(encode_base64_std(&digest));
        }
        cursor = content_end + 8;
    }
    None
}

/// Maps a static asset path to its canonical MIME `Content-Type` value.
pub fn content_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub(crate) fn read_index_prepaint_hash(root: &Path) -> Option<String> {
    let resolved = resolve_confined_regular_file(root, &["index.html"]).ok()??;
    let bytes = read_regular_capped(&resolved, MAX_STATIC_FILE_BYTES).ok()?;
    compute_inline_prepaint_hash(std::str::from_utf8(&bytes).ok()?)
}

pub(crate) fn has_ctl(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f) || s.chars().any(char::is_control)
}

pub(crate) fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b))
}

pub(crate) fn is_safe_header_field_value(v: &str) -> bool {
    v.len() <= MAX_HEADER_VALUE_LEN && v.bytes().all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
}

pub(crate) fn parse_request_head(raw: &[u8]) -> Option<ParsedRequest> {
    if raw
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n')) || b == 0x7f)
    {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some()
        || !is_http_token(method)
        || target.is_empty()
        || target.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return None;
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return None;
    }

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADER_COUNT || line.contains(['\r', '\n']) {
            return None;
        }
        let (name, value) = line.split_once(':')?;
        if !is_http_token(name) {
            return None;
        }
        headers.push((
            name.to_ascii_lowercase(),
            value.trim_matches([' ', '\t']).to_string(),
        ));
    }

    Some(ParsedRequest {
        method: method.to_string(),
        target: target.to_string(),
        headers,
    })
}

pub(crate) fn validate_host(headers: &[(String, String)], expected_host: &str) -> bool {
    let mut matched = false;
    for (name, value) in headers {
        if name == "host" {
            if matched || value != expected_host {
                return false;
            }
            matched = true;
        }
    }
    matched
}

pub(crate) fn validate_origin(headers: &[(String, String)], expected_origin: &str) -> bool {
    let mut seen = false;
    for (name, value) in headers {
        if name == "origin" {
            if seen || value != expected_origin {
                return false;
            }
            seen = true;
        }
    }
    true
}

pub(crate) fn validate_fetch_site(headers: &[(String, String)]) -> bool {
    for (name, value) in headers {
        if name == "sec-fetch-site" && value != "same-origin" && value != "none" {
            return false;
        }
    }
    true
}

pub(crate) fn parse_safe_path(target: &str) -> PathDecision {
    let raw_path = target.split(['?', '#']).next().unwrap_or("");
    if !raw_path.starts_with('/') {
        return PathDecision::Forbidden;
    }
    if raw_path.starts_with(RESERVED_PREFIX) {
        return PathDecision::NotFound;
    }
    if !raw_path_is_clean(raw_path) {
        return PathDecision::Forbidden;
    }
    let Ok(decoded) = percent_decode_str(raw_path).decode_utf8() else {
        return PathDecision::Forbidden;
    };
    if decoded.contains('\0') || decoded.contains('\\') {
        return PathDecision::Forbidden;
    }
    let mut segments = Vec::new();
    for seg in decoded.trim_start_matches('/').split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return PathDecision::Forbidden;
        }
        segments.push(seg.to_string());
    }
    if segments.is_empty() {
        segments.push("index.html".to_string());
    }
    PathDecision::Segments(segments)
}

pub(crate) fn looks_like_asset(segments: &[String]) -> bool {
    if is_immutable_dir(segments) {
        return true;
    }
    segments.last().is_some_and(|last| last.contains('.'))
}

pub(crate) fn cache_control_for(segments: &[String], is_index: bool) -> &'static str {
    if is_index {
        "no-store"
    } else if is_immutable_dir(segments) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

pub(crate) fn resolve_confined_regular_file(
    canonical_root: &Path,
    segments: &[impl AsRef<str>],
) -> Result<Option<PathBuf>, u16> {
    let root = canonical_root.components().as_path();
    let mut cursor = root.to_path_buf();
    for seg in segments {
        cursor.push(seg.as_ref());
        let meta = match fs::symlink_metadata(&cursor) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(403),
        };
        if meta.file_type().is_symlink() {
            return Err(403);
        }
    }
    let meta = fs::symlink_metadata(cursor.components().as_path()).map_err(|_| 404u16)?;
    if meta.file_type().is_symlink() {
        return Err(403);
    }
    if !meta.file_type().is_file() {
        return Err(404);
    }
    if meta.len() > MAX_STATIC_FILE_BYTES {
        return Err(403);
    }
    let resolved = fs::canonicalize(&cursor).map_err(|_| 403u16)?;
    if !resolved.starts_with(root) {
        return Err(403);
    }
    Ok(Some(resolved))
}

pub(crate) fn split_target(target: &str) -> (&str, Option<&str>) {
    let no_frag = target.split('#').next().unwrap_or("");
    match no_frag.split_once('?') {
        Some((path, query)) => (path, (!query.is_empty()).then_some(query)),
        None => (no_frag, None),
    }
}

pub(crate) fn is_no_spa_fallback_path(raw_path: &str) -> bool {
    raw_path
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("/api/"))
        || raw_path.starts_with("/webapp/")
        || raw_path.starts_with("/__wings_ws/")
        || is_plugin_source_path(raw_path)
        || raw_path == "/ws"
}

pub(crate) fn is_ws_proxy_path(raw_path: &str) -> bool {
    raw_path.starts_with("/__wings_ws/")
}

pub(crate) fn is_plugin_source_path(raw_path: &str) -> bool {
    raw_path == super::plugin_source::PLUGIN_SOURCE_PATH
}

pub(crate) fn is_api_proxy_path(raw_path: &str) -> bool {
    if !raw_path.starts_with("/api/") || raw_path == "/api/ws" || raw_path.starts_with("/api/ws/") {
        return false;
    }
    let Ok(decoded) = percent_decode_str(raw_path).decode_utf8() else {
        return true;
    };
    let mut segs = decoded.split('/').filter(|s| !s.is_empty() && *s != ".");
    !(segs.next() == Some("api") && segs.next().is_some_and(|s| s.eq_ignore_ascii_case("ws")))
}

/// Endpoint path for experiment variant evaluation
/// (`6ecdb1f5:apps/desktop/src/lib/experiments.ts:4`).
pub const EXPERIMENTS_EVALUATE_PATH: &str = "/api/webapp/experiments/evaluate";

/// True when `raw_path` targets `POST /api/webapp/experiments/evaluate`
/// (ignoring any query string or fragment).
pub fn is_experiments_evaluate_path(raw_path: &str) -> bool {
    split_target(raw_path.trim()).0 == EXPERIMENTS_EVALUATE_PATH
}

pub(crate) fn is_transfer_api_path(raw_path: &str) -> bool {
    let (path, query) = split_target(raw_path);
    let Some(rest) = path.strip_prefix("/api/ops/transfer/") else {
        return false;
    };
    if rest.is_empty() || !is_api_proxy_path(path) || !is_safe_api_target(path, query) {
        return false;
    }
    let lower = rest.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") {
        return false;
    }
    rest.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

pub(crate) fn is_reserved_segment(segments: &[String]) -> bool {
    segments
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case("api") || first == "webapp")
        || (segments.len() == 1 && segments[0] == "ws")
}

pub(crate) fn is_safe_api_target(raw_path: &str, raw_query: Option<&str>) -> bool {
    if !raw_path.starts_with("/api/")
        || !raw_path_is_clean(raw_path)
        || raw_path.contains("..")
        || raw_path.contains('@')
        || raw_path.contains("://")
        || has_ctl(raw_path)
    {
        return false;
    }
    let lower = raw_path.to_ascii_lowercase();
    if lower.contains("%2e%2e")
        || lower.contains("%0d")
        || lower.contains("%0a")
        || lower.contains("%40")
    {
        return false;
    }
    let Ok(decoded) = percent_decode_str(raw_path).decode_utf8() else {
        return false;
    };
    if decoded.contains('\0')
        || decoded.contains('\\')
        || decoded.contains('@')
        || decoded.contains("://")
        || has_ctl(&decoded)
        || decoded.split('/').any(|seg| seg == "..")
    {
        return false;
    }
    if let Some(query) = raw_query
        && (has_ctl(query) || query.contains(['\\', '#']))
    {
        return false;
    }
    true
}

pub(crate) fn parse_body_length(
    headers: &[(String, String)],
    max_bytes: usize,
) -> Result<usize, u16> {
    let mut length: Option<usize> = None;
    for (name, value) in headers {
        if name == "transfer-encoding" {
            return Err(400);
        }
        if name == "content-length" {
            if length.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(400);
            }
            let parsed = value.parse::<usize>().map_err(|_| 413u16)?;
            if parsed > max_bytes {
                return Err(413);
            }
            length = Some(parsed);
        }
    }
    Ok(length.unwrap_or(0))
}

pub(crate) fn canonical_proxy_request_header(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "content-type" => Some("content-type"),
        "accept" => Some("accept"),
        "accept-language" => Some("accept-language"),
        "cache-control" => Some("cache-control"),
        "if-none-match" => Some("if-none-match"),
        "if-modified-since" => Some("if-modified-since"),
        "range" => Some("range"),
        "x-requested-with" => Some("x-requested-with"),
        _ => None,
    }
}

pub(crate) fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        422 => "Unprocessable Entity",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

fn is_immutable_dir(segments: &[String]) -> bool {
    segments.first().is_some_and(|first| {
        matches!(
            first.as_str(),
            "assets" | "emojibase" | "ds-assets" | "hermes-frames" | "licenses"
        )
    })
}

fn raw_path_is_clean(raw_path: &str) -> bool {
    if raw_path.contains('\0') || raw_path.contains('\\') {
        return false;
    }
    let lower = raw_path.to_ascii_lowercase();
    !lower.contains("%00") && !lower.contains("%5c")
}

fn find_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle_lower.len()).position(|w| {
        w.iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

fn script_tag_is_external_or_non_classic(open_tag: &str) -> bool {
    let lower = open_tag.to_ascii_lowercase();
    if extract_html_attr(&lower, "src").is_some() {
        return true;
    }
    if let Some(script_type) = extract_html_attr(&lower, "type") {
        let trimmed = script_type.trim();
        return !trimmed.is_empty()
            && trimmed != "text/javascript"
            && trimmed != "application/javascript";
    }
    false
}

fn extract_html_attr<'a>(lower_tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = lower_tag
        .trim_start_matches("<script")
        .trim_end_matches('>')
        .trim_end_matches('/');
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let key_end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '=')
            .unwrap_or(rest.len());
        let key = &rest[..key_end];
        rest = rest[key_end..].trim_start();
        let val = if let Some(after_eq) = rest.strip_prefix('=') {
            let after_eq = after_eq.trim_start();
            if let Some(quoted) = after_eq.strip_prefix('"') {
                let end = quoted.find('"').unwrap_or(quoted.len());
                rest = quoted.get(end + 1..).unwrap_or("");
                &quoted[..end]
            } else if let Some(quoted) = after_eq.strip_prefix('\'') {
                let end = quoted.find('\'').unwrap_or(quoted.len());
                rest = quoted.get(end + 1..).unwrap_or("");
                &quoted[..end]
            } else {
                let end = after_eq
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(after_eq.len());
                rest = &after_eq[end..];
                &after_eq[..end]
            }
        } else {
            ""
        };
        if key == name {
            return Some(val);
        }
    }
    None
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;

#[cfg(test)]
#[test]
fn api_path_and_segment_checks_are_ascii_case_insensitive() {
    assert!(is_no_spa_fallback_path("/API/foo") && !is_no_spa_fallback_path("/abc\u{00e9}"));
    assert!(
        is_reserved_segment(&["API".into(), "foo".into()]) && is_reserved_segment(&["Api".into()])
    );
}
