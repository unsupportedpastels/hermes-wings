//! Containment checks, gateway fetch, and bounded cache for inline HTML preview documents.
//!
//! Files are only read when they are HTML and lie inside the owning tab's working directory.
//! Requests go through [`HttpProxyClient`] and are suppressed under process isolation guards.

use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::Value;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::http_proxy::{HttpProxyClient, ProxyRequest, ProxyResponse};
use wings_transcript::directives::is_html_file;
use wings_webview::guards::real_web_view_denied;

use crate::live_rest::{percent_encode, shared_runtime};

/// Largest accepted HTML document (2 MiB).
pub(crate) const MAX_PREVIEW_DOC_BYTES: usize = 2 * 1024 * 1024;
/// Largest accepted response body, leaving room for JSON escaping of a full document.
pub(crate) const MAX_PREVIEW_BODY_BYTES: usize = 5 * 1024 * 1024;
/// Most cached documents.
pub(crate) const MAX_PREVIEW_DOCS: usize = 8;
/// Most cached document bytes in total (4 MiB).
pub(crate) const MAX_PREVIEW_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const READ_TEXT_PATH: &str = "/api/fs/read-text";

/// Why a preview falls back to its static card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewFetchError {
    /// Not HTML, no working directory, or outside it.
    NotAllowed,
    /// Network access is disabled in this process.
    Denied,
    /// The gateway could not be reached or refused the read.
    Unavailable,
    /// The response was not a complete, non-empty text document within limits.
    InvalidDocument,
}

fn is_windows_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    drive || path.starts_with("\\\\")
}

fn clean_path(path: &str) -> String {
    let slashed = path.trim().replace('\\', "/");
    match slashed.trim_end_matches('/') {
        "" => "/".to_owned(),
        trimmed => trimmed.to_owned(),
    }
}

/// Folds case for drive and UNC paths, which compare case-insensitively.
fn comparison_path(clean: &str) -> String {
    let b = clean.as_bytes();
    let drive = b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b.get(2).is_none_or(|&c| c == b'/');
    if drive || clean.starts_with("//") {
        clean.to_lowercase()
    } else {
        clean.to_owned()
    }
}

/// Returns the cleaned path with Windows drive and UNC case folded for comparison.
pub(crate) fn path_key(path: &str) -> String {
    comparison_path(&clean_path(path))
}

/// Returns `true` when `path` is `cwd` or lies beneath it.
///
/// Fails closed for a blank `cwd` and for any `.` or `..` segment, whose target is unknowable.
pub(crate) fn is_contained_path(cwd: &str, path: &str) -> bool {
    if cwd.trim().is_empty()
        || path.trim().is_empty()
        || path
            .split(['/', '\\'])
            .any(|seg| matches!(seg.trim(), "." | ".."))
    {
        return false;
    }
    let (parent, child) = (clean_path(cwd), clean_path(path));
    if parent == "/" {
        return child.starts_with('/') && !child.starts_with("//");
    }
    let (parent, child) = (comparison_path(&parent), comparison_path(&child));
    child
        .strip_prefix(&parent)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Resolves a directive's `file` against the owning tab's `cwd`.
pub(crate) fn resolve_preview_path(cwd: Option<&str>, file: &str) -> Option<String> {
    let (cwd, file) = (cwd?.trim(), file.trim());
    let absolute_cwd = cwd.starts_with('/') || is_windows_absolute(cwd);
    if !absolute_cwd || !is_html_file(file) || file.chars().any(char::is_control) {
        return None;
    }
    let has_scheme = file.contains("://") || file.to_ascii_lowercase().starts_with("file:");
    let resolved = if file.starts_with('/') || is_windows_absolute(file) {
        file.to_owned()
    } else if has_scheme || file.starts_with('~') {
        return None;
    } else {
        let sep = if is_windows_absolute(cwd) && !cwd.contains('/') {
            '\\'
        } else {
            '/'
        };
        format!("{}{sep}{file}", cwd.trim_end_matches(['/', '\\']))
    };
    is_contained_path(cwd, &resolved).then_some(resolved)
}

fn build_query(path: &str, profile: Option<&str>, session_id: Option<&str>) -> String {
    let mut query = format!("path={}&full_html=true", percent_encode(path));
    for (key, raw) in [("profile", profile), ("session_id", session_id)] {
        if let Some(value) = raw
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
        {
            query.push_str(&format!("&{key}={}", percent_encode(value)));
        }
    }
    query
}

fn parse_response(status: u16, body: &[u8]) -> Result<Arc<str>, PreviewFetchError> {
    if !(200..=299).contains(&status) {
        return Err(PreviewFetchError::Unavailable);
    }
    let invalid = PreviewFetchError::InvalidDocument;
    if body.len() > MAX_PREVIEW_BODY_BYTES {
        return Err(invalid);
    }
    let value: Value = serde_json::from_slice(body).map_err(|_| invalid)?;
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = value.get("text").and_then(Value::as_str).ok_or(invalid)?;
    // Half a document would run half its scripts, so truncated reads keep the static card.
    if flag("binary")
        || flag("truncated")
        || text.trim().is_empty()
        || text.len() > MAX_PREVIEW_DOC_BYTES
    {
        return Err(invalid);
    }
    Ok(Arc::from(text))
}

fn forward(proxy: &HttpProxyClient, req: ProxyRequest) -> Option<ProxyResponse> {
    let client = proxy.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    shared_runtime()?.spawn(async move {
        let result = client
            .forward_async_with_limit(&req, MAX_PREVIEW_BODY_BYTES)
            .await;
        let _ = tx.send(result);
    });
    rx.recv().ok()?.ok()
}

/// Reads one contained HTML document. Blocks, so call it from a background thread, and only
/// after the message has stopped streaming.
pub(crate) fn fetch_preview_doc(
    proxy: &HttpProxyClient,
    cwd: Option<&str>,
    file: &str,
    profile: Option<&str>,
    session_id: Option<&str>,
) -> Result<Arc<str>, PreviewFetchError> {
    let path = resolve_preview_path(cwd, file).ok_or(PreviewFetchError::NotAllowed)?;
    if real_web_view_denied() || os_keychain_denied() {
        return Err(PreviewFetchError::Denied);
    }
    let req = ProxyRequest {
        method: "GET".into(),
        path: READ_TEXT_PATH.into(),
        query: Some(build_query(&path, profile, session_id)),
        ..Default::default()
    };
    let resp = forward(proxy, req).ok_or(PreviewFetchError::Unavailable)?;
    parse_response(resp.status, &resp.body)
}

/// Identity of a cached document; a connection or profile change never reuses another's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewDocKey {
    pub generation: u64,
    pub profile: String,
    pub session_id: String,
    pub path: String,
}

/// FIFO cache of fetched documents, bounded by entry count and total bytes.
#[derive(Debug, Default)]
pub(crate) struct PreviewDocCache {
    entries: VecDeque<(PreviewDocKey, Arc<str>)>,
    total_bytes: usize,
}

impl PreviewDocCache {
    /// Returns the cached document for `key`.
    pub(crate) fn get(&self, key: &PreviewDocKey) -> Option<Arc<str>> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, doc)| Arc::clone(doc))
    }

    /// Stores `doc`, evicting the oldest entries beyond either bound.
    pub(crate) fn insert(&mut self, key: PreviewDocKey, doc: Arc<str>) {
        if let Some(at) = self.entries.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.entries.remove(at)
        {
            self.total_bytes -= old.len();
        }
        if doc.len() > MAX_PREVIEW_DOC_BYTES {
            return;
        }
        self.total_bytes += doc.len();
        self.entries.push_back((key, doc));
        while self.entries.len() > MAX_PREVIEW_DOCS || self.total_bytes > MAX_PREVIEW_TOTAL_BYTES {
            let Some((_, old)) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes -= old.len();
        }
    }

    /// Drops every document (connection, profile, or session change).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

#[cfg(test)]
#[path = "inline_preview_fetch_tests.rs"]
mod tests;
