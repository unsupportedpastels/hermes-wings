//! `hermes-preview://` custom URI scheme handler backed by `policy::open_preview_response`.

use crate::policy;

/// Maximum buffered preview response size placed into an in-memory COM `IStream`.
/// Ranged media requests are already capped at [`policy::OPEN_RANGE_CHUNK`] (8 MiB).
#[cfg(target_os = "windows")]
pub(super) const MAX_PREVIEW_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

#[cfg(target_os = "windows")]
const PREVIEW_FILTER_PATTERN: &str = "hermes-preview://*";

/// Returns `true` when `url` starts with the `hermes-preview://` scheme and has no control chars.
pub(super) fn is_preview_scheme_url(url: &str) -> bool {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let Some((scheme, _)) = url.split_once("://") else {
        return false;
    };
    scheme.eq_ignore_ascii_case(policy::PREVIEW_SCHEME)
}

/// Maps HTTP response status codes produced by [`policy::open_preview_response`] to reason phrases.
pub(super) fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        403 => "Forbidden",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        _ => "Error",
    }
}

/// Formats response headers as `CRLF`-delimited lines, skipping entries with CR, LF, or NUL.
pub(super) fn format_response_headers(headers: &[(String, String)]) -> String {
    let mut out = String::new();
    for (name, value) in headers {
        if name.is_empty()
            || name.contains(['\r', '\n', '\0', ':'])
            || value.contains(['\r', '\n', '\0'])
        {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out
}

/// Reads a [`policy::PreviewBody`] into memory up to `max_bytes`, failing closed on overflow.
pub(super) fn collect_preview_body(body: policy::PreviewBody, max_bytes: usize) -> Option<Vec<u8>> {
    match body {
        policy::PreviewBody::Bytes(bytes) => (bytes.len() <= max_bytes).then_some(bytes),
        policy::PreviewBody::File(mut stream) => {
            let total = usize::try_from(stream.remaining()).ok()?;
            if total > max_bytes {
                return None;
            }
            let mut out = Vec::with_capacity(total.min(policy::OPEN_RANGE_CHUNK as usize));
            while let Some(chunk) = stream.next_chunk().ok()? {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    return None;
                }
                out.extend_from_slice(&chunk);
            }
            Some(out)
        }
    }
}

/// Registers the `hermes-preview://*` resource-request filter for all contexts and source kinds.
#[cfg(target_os = "windows")]
pub(super) fn register_preview_filter(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
) -> Result<(), String> {
    use ::windows_core::{Interface, PCWSTR};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
        ICoreWebView2_22,
    };

    let pattern = super::dialogs::encode_wide(PREVIEW_FILTER_PATTERN)?;
    if let Ok(wv22) = webview.cast::<ICoreWebView2_22>() {
        // SAFETY: `wv22` is a live `ICoreWebView2_22` and `pattern` is NUL-terminated UTF-16.
        unsafe {
            wv22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                PCWSTR(pattern.as_ptr()),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )
        }
        .map_err(|err| format!("failed to register preview filter: {err}"))
    } else {
        // SAFETY: `webview` is a live `ICoreWebView2` and `pattern` is NUL-terminated UTF-16.
        unsafe {
            webview.AddWebResourceRequestedFilter(
                PCWSTR(pattern.as_ptr()),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            )
        }
        .map_err(|err| format!("failed to register preview filter: {err}"))
    }
}

/// Serves an intercepted `hermes-preview://` request through [`policy::open_preview_response`].
#[cfg(target_os = "windows")]
pub(super) fn handle_web_resource_requested(
    shared: &std::rc::Rc<super::Shared>,
    env: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment,
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebResourceRequestedEventArgs,
) {
    use std::time::Instant;

    use ::windows::Win32::UI::Shell::SHCreateMemStream;
    use ::windows_core::{Interface, PCWSTR, PWSTR, w};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT,
        ICoreWebView2WebResourceRequestedEventArgs2,
    };
    use webview2_com::take_pwstr;

    // SAFETY: `args` is a live callback argument on the STA UI thread; `PWSTR` results are freed via `take_pwstr`.
    let (uri, is_document_req, range) = unsafe {
        let Ok(request) = args.Request() else {
            return;
        };
        let mut raw_uri = PWSTR::null();
        if request.Uri(&mut raw_uri).is_err() {
            return;
        }
        let uri = take_pwstr(raw_uri);
        if !is_preview_scheme_url(&uri) {
            return;
        }
        let mut ctx = Default::default();
        let is_doc_ctx = args.ResourceContext(&mut ctx).is_ok()
            && ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
        let is_doc_source = args
            .cast::<ICoreWebView2WebResourceRequestedEventArgs2>()
            .ok()
            .is_none_or(|a2| {
                let mut kind = Default::default();
                a2.RequestedSourceKind(&mut kind).is_ok()
                    && kind == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT
            });
        let range = request.Headers().ok().and_then(|headers| {
            let mut raw = PWSTR::null();
            headers
                .GetHeader(w!("Range"), &mut raw)
                .ok()
                .map(|()| take_pwstr(raw))
                .filter(|v| !v.is_empty())
        });
        (uri, is_doc_ctx && is_doc_source, range)
    };

    let main_frame = is_document_req
        && shared
            .host_nav
            .borrow_mut()
            .take_approved_document_cap(&uri, Instant::now());
    let gate = shared.gate.borrow().clone();
    let served = policy::open_preview_response(
        &uri,
        main_frame,
        range.as_deref(),
        &gate,
        &shared.host.file_scope,
    )
    .and_then(|resp| {
        let bytes = collect_preview_body(resp.body, MAX_PREVIEW_RESPONSE_BYTES)?;
        Some((resp.status, resp.headers, bytes))
    });

    let Some((status, headers, bytes)) = served else {
        // SAFETY: `env` and `args` are live COM interfaces on the STA UI thread.
        unsafe {
            if let Ok(resp) = env.CreateWebResourceResponse(None, 404, w!("Not Found"), w!("")) {
                let _ = args.SetResponse(&resp);
            }
        }
        return;
    };

    let Ok(reason_w) = super::dialogs::encode_wide(reason_phrase(status)) else {
        return;
    };
    let Ok(headers_w) = super::dialogs::encode_wide(&format_response_headers(&headers)) else {
        return;
    };
    let init = if bytes.is_empty() {
        None
    } else {
        Some(bytes.as_slice())
    };
    // SAFETY: `SHCreateMemStream` copies `init` synchronously into a COM-owned memory stream;
    // `reason_w` and `headers_w` are NUL-terminated UTF-16 buffers live across `CreateWebResourceResponse`.
    unsafe {
        if let Some(stream) = SHCreateMemStream(init)
            && let Ok(resp) = env.CreateWebResourceResponse(
                &stream,
                i32::from(status),
                PCWSTR(reason_w.as_ptr()),
                PCWSTR(headers_w.as_ptr()),
            )
        {
            let _ = args.SetResponse(&resp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        collect_preview_body, format_response_headers, is_preview_scheme_url, reason_phrase,
    };
    use crate::policy::PreviewBody;

    #[test]
    fn preview_scheme_detection_and_header_sanitization() {
        assert!(is_preview_scheme_url("hermes-preview://tok/sec/a.html"));
        assert!(is_preview_scheme_url("HERMES-PREVIEW://tok/sec/a.html"));
        assert!(!is_preview_scheme_url("https://example.com"));
        assert!(!is_preview_scheme_url("hermes-preview://tok/sec/a\r\nb"));
        assert!(!is_preview_scheme_url("hermes-preview://tok/sec/a\0b"));

        let headers = vec![
            ("Content-Type".into(), "text/html".into()),
            ("X-Bad\r\nInjected".into(), "1".into()),
            ("X-Bad-Val".into(), "a\r\nb".into()),
            ("Bad:Name".into(), "1".into()),
            ("".into(), "1".into()),
            ("Referrer-Policy".into(), "no-referrer".into()),
        ];
        assert_eq!(
            format_response_headers(&headers),
            "Content-Type: text/html\r\nReferrer-Policy: no-referrer\r\n"
        );
        assert_eq!(reason_phrase(200), "OK");
        assert_eq!(reason_phrase(206), "Partial Content");
        assert_eq!(reason_phrase(416), "Range Not Satisfiable");
        assert_eq!(reason_phrase(500), "Error");
    }

    #[test]
    fn collect_preview_body_enforces_size_limit() {
        assert_eq!(
            collect_preview_body(PreviewBody::Bytes(b"abc".to_vec()), 3),
            Some(b"abc".to_vec())
        );
        assert_eq!(
            collect_preview_body(PreviewBody::Bytes(b"abcd".to_vec()), 3),
            None
        );
    }
}
