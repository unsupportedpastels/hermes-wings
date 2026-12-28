//! `hermes-preview://` custom URI scheme handler backed by [`policy::open_preview_response`].

use std::io::Write;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::rc::Weak;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::Shared;
use super::ffi::{
    OpaquePtr, SOUP_MESSAGE_HEADERS_RESPONSE, WEBKIT_NETWORK_ERROR_FAILED, WebKitApi,
    cstr_to_opt_string, cstr_to_string, drop_box, guarded, to_cstring,
};
use crate::policy;

/// Returns `true` when `url` starts with `hermes-preview://` and contains no control characters.
pub(super) fn is_preview_scheme_url(url: &str) -> bool {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    url.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(policy::PREVIEW_SCHEME))
}

/// Maps HTTP status codes produced by [`policy::open_preview_response`] to reason phrases.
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

/// Filters out headers containing CR, LF, NUL, empty names, or `:` inside header names.
pub(super) fn sanitize_headers(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .filter(|(name, value)| {
            !name.is_empty()
                && !name.contains(['\r', '\n', '\0', ':'])
                && !value.contains(['\r', '\n', '\0'])
        })
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect()
}

/// Registers `hermes-preview` on `context` and marks it secure and CORS-enabled.
///
/// # Safety
/// `context` must be a live `WebKitWebContext*` on the GTK main thread.
// SAFETY: Caller passes a live `WebKitWebContext*` on the GTK main thread.
pub(super) unsafe fn register_preview_scheme(
    api: &WebKitApi,
    context: OpaquePtr,
    weak: Weak<Shared>,
) {
    let Ok(scheme_c) = to_cstring(policy::PREVIEW_SCHEME) else {
        return;
    };
    let user_data = Box::into_raw(Box::new(weak)).cast();
    // SAFETY: `context` is live; `drop_box::<Weak<Shared>>` frees `user_data` when `context` drops.
    unsafe {
        (api.webkit_web_context_register_uri_scheme)(
            context,
            scheme_c.as_ptr(),
            on_uri_scheme_request,
            user_data,
            Some(drop_box::<Weak<Shared>>),
        );
        let sec = (api.webkit_web_context_get_security_manager)(context);
        if !sec.is_null() {
            (api.webkit_security_manager_register_uri_scheme_as_secure)(sec, scheme_c.as_ptr());
            (api.webkit_security_manager_register_uri_scheme_as_cors_enabled)(
                sec,
                scheme_c.as_ptr(),
            );
        }
    }
}

extern "C" fn on_uri_scheme_request(request: OpaquePtr, user_data: OpaquePtr) {
    if request.is_null() {
        return;
    }
    let served = guarded(false, || {
        if user_data.is_null() {
            return false;
        }
        // SAFETY: `user_data` is a live `Box<Weak<Shared>>` owned by `WebKitWebContext`.
        let weak = unsafe { &*user_data.cast::<Weak<Shared>>() };
        let Some(shared) = weak.upgrade().filter(|s| s.alive.get()) else {
            return false;
        };
        serve_preview_request(&shared, request)
    });
    if !served && let Ok(api) = super::ffi::load_api() {
        // SAFETY: `request` is a live `WebKitURISchemeRequest*`; fail closed on refusal/teardown.
        unsafe { fail_scheme_request(api, request, "preview request refused") };
    }
}

fn serve_preview_request(shared: &Shared, request: OpaquePtr) -> bool {
    let api = shared.api;
    // SAFETY: `request` is live; `get_uri` and `get_http_headers` return borrowed pointers.
    let (uri, range) = unsafe {
        let uri = cstr_to_string((api.webkit_uri_scheme_request_get_uri)(request));
        let hdrs = (api.webkit_uri_scheme_request_get_http_headers)(request);
        let range = if hdrs.is_null() {
            None
        } else {
            cstr_to_opt_string((api.soup_message_headers_get_one)(hdrs, c"Range".as_ptr()))
        };
        (uri, range)
    };
    if !is_preview_scheme_url(&uri) {
        return false;
    }
    // `WebKitURISchemeRequest` has no `mainDocumentURL`, so require the host-minted
    // single-use capability token (fails closed when absent or already consumed).
    let main_frame = shared
        .host_nav
        .borrow_mut()
        .take_approved_document_cap(&uri, Instant::now());
    let gate = shared.gate.borrow().clone();
    let Some(resp) = policy::open_preview_response(
        &uri,
        main_frame,
        range.as_deref(),
        &gate,
        &shared.host.file_scope,
    ) else {
        return false;
    };

    let (stream, stream_len) = match resp.body {
        policy::PreviewBody::Bytes(bytes) => {
            let Ok(len_i64) = i64::try_from(bytes.len()) else {
                return false;
            };
            // SAFETY: Copies `bytes` into a GLib-owned allocation transferred to `GBytes`.
            let stream = unsafe { bytes_to_input_stream(api, &bytes) };
            (stream, len_i64)
        }
        policy::PreviewBody::File(file_stream) => {
            let Ok(len_i64) = i64::try_from(file_stream.remaining()) else {
                return false;
            };
            let Some(stream) = stream_file_via_socketpair(api, file_stream) else {
                return false;
            };
            (stream, len_i64)
        }
    };
    if stream.is_null() {
        return false;
    }
    // SAFETY: `stream` is a live caller-owned `GInputStream*`; `response` refs it.
    let response = unsafe { (api.webkit_uri_scheme_response_new)(stream, stream_len) };
    // SAFETY: Drop our local ref after `webkit_uri_scheme_response_new` completes.
    unsafe { (api.g_object_unref)(stream) };
    if response.is_null() {
        return false;
    }

    let clean_headers = sanitize_headers(&resp.headers);
    let reason = to_cstring(reason_phrase(resp.status)).ok();
    // SAFETY: `response` is a newly constructed `WebKitURISchemeResponse*`.
    unsafe {
        let reason_ptr = reason.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        (api.webkit_uri_scheme_response_set_status)(response, u32::from(resp.status), reason_ptr);
    }

    // SAFETY: Creates a caller-owned `SoupMessageHeaders` for response headers.
    let soup_headers = unsafe { (api.soup_message_headers_new)(SOUP_MESSAGE_HEADERS_RESPONSE) };
    if soup_headers.is_null() {
        // SAFETY: Release `response` on allocation failure.
        unsafe { (api.g_object_unref)(response) };
        return false;
    }
    for (name, value) in clean_headers {
        let (Ok(cn), Ok(cv)) = (to_cstring(name), to_cstring(value)) else {
            continue;
        };
        // SAFETY: `soup_headers`, `cn`, and `cv` are valid; `soup_message_headers_append` copies strings.
        unsafe {
            (api.soup_message_headers_append)(soup_headers, cn.as_ptr(), cv.as_ptr());
            if name.eq_ignore_ascii_case("content-type") {
                (api.webkit_uri_scheme_response_set_content_type)(response, cv.as_ptr());
            }
        }
    }
    // SAFETY: `webkit_uri_scheme_response_set_http_headers` is `transfer-full` on `soup_headers`,
    // so `soup_headers` must NOT be unreffed after this call.
    unsafe {
        (api.webkit_uri_scheme_response_set_http_headers)(response, soup_headers);
        (api.webkit_uri_scheme_request_finish_with_response)(request, response);
        (api.g_object_unref)(response);
    }
    true
}

// SAFETY: `api` is live; returns null or a caller-owned `GInputStream*`.
unsafe fn bytes_to_input_stream(api: &WebKitApi, bytes: &[u8]) -> OpaquePtr {
    // SAFETY: `g_malloc` allocates `bytes.len().max(1)` bytes; copied and owned by `g_bytes_new_take`.
    unsafe {
        let alloc_len = bytes.len().max(1);
        let buf = (api.g_malloc)(alloc_len);
        if buf.is_null() {
            return std::ptr::null_mut();
        }
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), bytes.len());
        }
        let gbytes = (api.g_bytes_new_take)(buf, bytes.len());
        if gbytes.is_null() {
            (api.g_free)(buf);
            return std::ptr::null_mut();
        }
        let stream = (api.g_memory_input_stream_new_from_bytes)(gbytes);
        (api.g_bytes_unref)(gbytes);
        stream
    }
}

/// Maximum concurrent background threads streaming `PreviewBody::File` socketpairs.
pub(super) const MAX_CONCURRENT_FILE_STREAMS: usize = 16;

static ACTIVE_FILE_STREAMS: AtomicUsize = AtomicUsize::new(0);

/// RAII concurrency slot capping in-flight preview file streaming threads.
pub(super) struct StreamSlot {
    counter: &'static AtomicUsize,
}

impl StreamSlot {
    /// Attempts to reserve one slot from `counter` when fewer than `limit` are active.
    pub(super) fn try_acquire(counter: &'static AtomicUsize, limit: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        while cur < limit {
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self { counter }),
                Err(next) => cur = next,
            }
        }
        None
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

fn stream_file_via_socketpair(
    api: &WebKitApi,
    mut file_stream: policy::FileStream,
) -> Option<OpaquePtr> {
    let slot = StreamSlot::try_acquire(&ACTIVE_FILE_STREAMS, MAX_CONCURRENT_FILE_STREAMS)?;
    let (reader, mut writer) = UnixStream::pair().ok()?;
    let read_fd = reader.into_raw_fd();
    // SAFETY: `read_fd` is an owned CLOEXEC Unix stream fd; `close_fd = 1` transfers ownership
    // to GLib only when `g_unix_input_stream_new` returns non-null.
    let stream = unsafe { (api.g_unix_input_stream_new)(read_fd, 1) };
    if stream.is_null() {
        // SAFETY: `g_unix_input_stream_new` returned null and did not take ownership of `read_fd`.
        drop(unsafe { OwnedFd::from_raw_fd(read_fd) });
        return None;
    }
    let spawned = std::thread::Builder::new()
        .name("wings-preview-stream".into())
        .spawn(move || {
            let _slot = slot;
            while let Ok(Some(chunk)) = file_stream.next_chunk() {
                if writer.write_all(&chunk).is_err() {
                    break;
                }
            }
        });
    if spawned.is_err() {
        // SAFETY: `stream` owns `read_fd` and closes it when unreffed.
        unsafe { (api.g_object_unref)(stream) };
        return None;
    }
    Some(stream)
}

// SAFETY: `request` must be a live `WebKitURISchemeRequest*` on the GTK main thread.
unsafe fn fail_scheme_request(api: &WebKitApi, request: OpaquePtr, msg: &str) {
    let c_msg = to_cstring(msg).unwrap_or_else(|()| c"request failed".to_owned());
    // SAFETY: Creates a `GError`, finishes `request` with it, and frees `GError`.
    unsafe {
        let quark = (api.webkit_network_error_quark)();
        let err = (api.g_error_new_literal)(quark, WEBKIT_NETWORK_ERROR_FAILED, c_msg.as_ptr());
        if !err.is_null() {
            (api.webkit_uri_scheme_request_finish_error)(request, err);
            (api.g_error_free)(err);
        }
    }
}
