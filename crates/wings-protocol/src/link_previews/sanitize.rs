//! Response-field bounds and returned-URL sanitization for link previews.

use super::{GitHubPrPreview, LinearIssuePreview, parse_github_pr_url, parse_linear_issue_url};
use crate::api::Connection;
use crate::http_proxy::connection_identity_digest;
use std::collections::HashMap;
use std::fmt::Write as _;
use url::Url;

const MAX_TITLE_CHARS: usize = 256;
const MAX_EXCERPT_CHARS: usize = 280;
const MAX_META_CHARS: usize = 128;
const MAX_LABELS: usize = 8;
const MAX_URL_BYTES: usize = 2048;

fn truncate_chars(s: &mut String, max: usize) {
    if let Some((idx, _)) = s.char_indices().nth(max) {
        s.truncate(idx);
        s.push('…');
    }
}

fn sanitize_url(raw: &mut String, valid: bool) {
    if raw.is_empty() {
        return;
    }
    let trimmed = raw.trim();
    if !valid
        || trimmed.is_empty()
        || trimmed.len() > MAX_URL_BYTES
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        raw.clear();
        return;
    }
    match Url::parse(trimmed) {
        Ok(mut parsed) => {
            parsed.set_query(None);
            parsed.set_fragment(None);
            if parsed.as_str().len() > MAX_URL_BYTES {
                raw.clear();
            } else {
                *raw = parsed.into();
            }
        }
        Err(_) => raw.clear(),
    }
}

pub(super) fn sanitize_pr(mut p: GitHubPrPreview) -> GitHubPrPreview {
    truncate_chars(&mut p.title, MAX_TITLE_CHARS);
    truncate_chars(&mut p.body_excerpt, MAX_EXCERPT_CHARS);
    truncate_chars(&mut p.owner, 64);
    for f in [&mut p.repo, &mut p.head_ref, &mut p.base_ref, &mut p.author] {
        truncate_chars(f, MAX_META_CHARS);
    }
    truncate_chars(&mut p.updated_at, 64);
    let valid_url = parse_github_pr_url(&p.url).is_some();
    sanitize_url(&mut p.url, valid_url);
    p
}

pub(super) fn sanitize_issue(mut i: LinearIssuePreview) -> LinearIssuePreview {
    truncate_chars(&mut i.title, MAX_TITLE_CHARS);
    truncate_chars(&mut i.description_excerpt, MAX_EXCERPT_CHARS);
    for f in [&mut i.assignee, &mut i.team_name, &mut i.project_name] {
        truncate_chars(f, MAX_META_CHARS);
    }
    for f in [
        &mut i.workspace,
        &mut i.state_name,
        &mut i.priority_label,
        &mut i.updated_at,
    ] {
        truncate_chars(f, 64);
    }
    for f in [&mut i.identifier, &mut i.state_color, &mut i.team_key] {
        truncate_chars(f, 32);
    }
    i.labels.truncate(MAX_LABELS);
    for lbl in &mut i.labels {
        truncate_chars(&mut lbl.name, 64);
        truncate_chars(&mut lbl.color, 32);
    }
    let valid_url = parse_linear_issue_url(&i.url).is_some();
    sanitize_url(&mut i.url, valid_url);
    i
}

pub(super) fn is_blocked_runtime_header(key: &str, auth_name: Option<&str>) -> bool {
    crate::http_proxy::is_reserved_runtime_header(key)
        || auth_name.is_some_and(|n| key.eq_ignore_ascii_case(n))
}

pub(super) fn strip_markdown_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(u8, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if let Some((fc, flen)) = fence {
            let run = trimmed.bytes().take_while(|&b| b == fc).count();
            if indent <= 3 && run >= flen && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            out.push('\n');
            continue;
        }
        if indent <= 3
            && let Some(&fc) = trimmed
                .as_bytes()
                .first()
                .filter(|b| matches!(b, b'`' | b'~'))
        {
            let run = trimmed.bytes().take_while(|&b| b == fc).count();
            if run >= 3 && (fc == b'~' || !trimmed[run..].contains('`')) {
                fence = Some((fc, run));
                out.push('\n');
                continue;
            }
        }
        strip_inline_code(line, &mut out);
    }
    out
}

pub(super) fn strip_inline_code(line: &str, out: &mut String) {
    let b = line.as_bytes();
    if !b.contains(&b'`') {
        out.push_str(line);
        return;
    }
    let mut runs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'`' {
            let run = b[i..].iter().take_while(|&&c| c == b'`').count();
            runs.push((i, run));
            i += run;
        } else {
            i += 1;
        }
    }
    let mut next_same = vec![None; runs.len()];
    let mut last_seen = HashMap::new();
    for (idx, &(_, run)) in runs.iter().enumerate().rev() {
        next_same[idx] = last_seen.insert(run, idx);
    }
    let mut pos = 0;
    for (idx, &(start, run)) in runs.iter().enumerate() {
        if start < pos {
            continue;
        }
        out.push_str(&line[pos..start]);
        if let Some(close_idx) = next_same[idx] {
            let (close_start, close_run) = runs[close_idx];
            out.push(' ');
            pos = close_start + close_run;
        } else {
            out.push_str(&line[start..start + run]);
            pos = start + run;
        }
    }
    out.push_str(&line[pos..]);
}

pub(super) fn trim_trailing_url_punct(mut raw: &str) -> &str {
    fn get_counts<'a>(s: &str, cache: &'a mut Option<[usize; 4]>) -> &'a mut [usize; 4] {
        cache.get_or_insert_with(|| {
            let mut c = [0usize; 4];
            for b in s.bytes() {
                match b {
                    b'(' => c[0] += 1,
                    b')' => c[1] += 1,
                    b'[' => c[2] += 1,
                    b']' => c[3] += 1,
                    _ => {}
                }
            }
            c
        })
    }
    let mut counts: Option<[usize; 4]> = None;
    while let Some(&last) = raw.as_bytes().last() {
        let strip = match last {
            b',' | b'.' | b';' | b':' | b'!' | b'?' | b'"' | b'\'' | b'`' | b'>' => true,
            b')' => {
                let c = get_counts(raw, &mut counts);
                if c[1] > c[0] {
                    c[1] -= 1;
                    true
                } else {
                    false
                }
            }
            b']' => {
                let c = get_counts(raw, &mut counts);
                if c[3] > c[2] {
                    c[3] -= 1;
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if !strip {
            break;
        }
        raw = &raw[..raw.len() - 1];
    }
    raw
}

fn identity_prefix(base: &Url, conn: &Connection) -> String {
    let digest = connection_identity_digest(conn);
    let path = base.path().trim_end_matches('/');
    let mut out = String::with_capacity(64 + 2 + path.len());
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out.push_str("::");
    out.push_str(path);
    out
}

pub(super) fn endpoint_key(kind: &str, base: &Url, conn: &Connection) -> String {
    format!("{kind}::{}", identity_prefix(base, conn))
}

pub(super) fn preview_cache_key(
    kind: &str,
    base: &Url,
    conn: &Connection,
    ref_key: &str,
) -> String {
    let prof = match conn.profile.trim() {
        "" => "default",
        other => other,
    };
    format!("{kind}::{}::{prof}::{ref_key}", identity_prefix(base, conn))
}

/// Distinguishes a missing gateway route (older backend without the endpoint)
/// from a route-level `404` for a missing or inaccessible PR / Linear issue.
pub(super) fn is_missing_route_404(content_type: Option<&str>, body: &[u8]) -> bool {
    if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(body) {
        return map.len() == 1
            && map.get("detail").and_then(serde_json::Value::as_str) == Some("Not Found");
    }
    let is_json = content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("json"));
    if is_json {
        return false;
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let trimmed = text.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("not found")
        || trimmed.starts_with("<!")
        || trimmed
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("<html"))
}

pub(super) async fn classify_404<T>(
    resp: &mut reqwest::Response,
) -> Result<T, super::LinkPreviewError> {
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let take = chunk.len().min(4096_usize.saturating_sub(body.len()));
        body.extend_from_slice(&chunk[..take]);
        if body.len() >= 4096 {
            break;
        }
    }
    Err(if is_missing_route_404(ct.as_deref(), &body) {
        super::LinkPreviewError::Unsupported
    } else {
        super::LinkPreviewError::NotFound
    })
}

pub(super) async fn read_json_bounded<T: serde::de::DeserializeOwned>(
    resp: &mut reqwest::Response,
) -> Result<T, super::LinkPreviewError> {
    use super::LinkPreviewError::{InvalidResponse as Bad, Transport};
    let max = super::MAX_PREVIEW_RESPONSE_BYTES;
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err(Bad);
    }
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            Transport("preview request timed out")
        } else {
            Bad
        }
    })? {
        if chunk.len() > max - data.len() {
            return Err(Bad);
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| Bad)
}

pub(super) fn is_valid_github_owner(owner: &str) -> bool {
    let b = owner.as_bytes();
    (1..=39).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && !owner.contains("--")
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
}

pub(super) fn is_valid_github_repo(repo: &str) -> bool {
    let b = repo.as_bytes();
    (1..=100).contains(&b.len())
        && repo != "."
        && repo != ".."
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

pub(super) fn is_valid_linear_workspace(ws: &str) -> bool {
    let b = ws.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(super) fn is_valid_linear_identifier(id: &str) -> bool {
    let Some((team, digits)) = id.split_once('-') else {
        return false;
    };
    let (tb, db) = (team.as_bytes(), digits.as_bytes());
    (1..=10).contains(&tb.len())
        && tb[0].is_ascii_alphabetic()
        && tb[1..].iter().all(u8::is_ascii_alphanumeric)
        && (1..=10).contains(&db.len())
        && (b'1'..=b'9').contains(&db[0])
        && db[1..].iter().all(u8::is_ascii_digit)
}
