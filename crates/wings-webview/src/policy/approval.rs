use std::path::Path;

use super::file_scope::{FileScopeContext, file_pin_for, real_local_path};
use super::host_nav::HostNavTracker;
use super::navigation::{
    NavBlock, constant_time_eq, extract_capability_param, is_local_scheme, is_non_local_scheme,
    scheme_task_main_doc_ok, strip_capability_param,
};
use super::redact::{is_fragment_navigation, same_url_without_fragment, without_fragment};
use super::scheme::{FileGate, PREVIEW_SCHEME, preview_token};

/// The one main-frame `hermes-preview:` navigation the delegate approved and
/// whose document request has not started yet; the scheme handler judges a
/// request for exactly that URL as a document, everything else as a
/// subresource. Keyed by `(nav_ptr, url_without_fragment)` so no other
/// navigation's task can consume a confirmed approval even if WebKit's callback
/// ordering is violated. One slot, replaced by each approval: a fragment link
/// (no request follows) leaves it as it is (another load may be starting), a
/// navigation with no target frame (`_blank`, `window.open`; it asks for a
/// window, which is always denied, Hermes Desktop (`window-open-policy.ts:46-58`))
/// never records one ([`records_document_approval`](super::records_document_approval)), and a cancelled or
/// failed navigation clears it, so an approval never outlives its navigation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentApproval {
    pending: Option<(usize, String, Option<String>)>,
}

impl DocumentApproval {
    /// The delegate allowed a main-frame navigation from `current` (the
    /// committed page URL) to `target`. A same-document fragment navigation
    /// starts no document request, so it neither records nor clears anything.
    pub fn approve(&mut self, target: &str, current: &str) {
        if is_fragment_navigation(current, target) {
            return;
        }
        self.pending = Some((0, without_fragment(target).to_string(), None));
    }
    /// Same as [`Self::approve`], comparing `target` strictly against the last
    /// committed URL `committed` (never `webView.URL`, which WKWebView already
    /// sets to the provisional target before `decidePolicyForNavigationAction`,
    /// making every `#fragment` load look like a fragment navigation — `r8diag1`
    /// TRACE lines 225-226, 241-242, 257-258). When `is_reload` is true,
    /// approves only the committed document (non-empty `committed`, same URL
    /// ignoring `#fragment`).
    pub fn approve_against(&mut self, target: &str, committed: &str, is_reload: bool) {
        self.approve_for_against(0, target, committed, is_reload);
    }
    /// Same as [`Self::approve_against`], binding the approval to `nav_ptr`.
    pub fn approve_for_against(
        &mut self,
        nav_ptr: usize,
        target: &str,
        committed: &str,
        is_reload: bool,
    ) {
        self.approve_for_against_with_cap(nav_ptr, target, committed, is_reload, None);
    }
    /// Same as [`Self::approve_for_against`], additionally binding the approval
    /// to an optional single-use host-minted capability token (B3).
    pub fn approve_for_against_with_cap(
        &mut self,
        nav_ptr: usize,
        target: &str,
        committed: &str,
        is_reload: bool,
        cap: Option<String>,
    ) {
        if is_reload {
            if committed.is_empty() || !same_url_without_fragment(committed, target) {
                return;
            }
        } else if is_fragment_navigation(committed, target) {
            return;
        }
        self.pending = Some((nav_ptr, without_fragment(target).to_string(), cap));
    }
    /// Updates the navigation identity key of the pending approval (used when
    /// `loadRequest:` returns its `WKNavigation*` after `decide_action`).
    pub fn bind_nav_ptr(&mut self, nav_ptr: usize) {
        if let Some((ptr, _, _)) = &mut self.pending {
            *ptr = nav_ptr;
        }
    }
    /// Whether the pending approval carries a capability token.
    pub fn has_capability(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(_, _, cap)| cap.is_some())
    }
    /// The scheme handler sees `url`: true (once) when it is the approved document.
    pub fn take(&mut self, url: &str) -> bool {
        let nav_ptr = self.pending.as_ref().map(|(p, _, _)| *p).unwrap_or(0);
        self.take_for(nav_ptr, url)
    }
    /// The scheme handler sees `(nav_ptr, url)`: true (once) only when the
    /// navigation identity, the URL (ignoring `#fragment`), and any bound
    /// capability token (constant-time compare) all match.
    pub fn take_for(&mut self, nav_ptr: usize, url: &str) -> bool {
        let target = without_fragment(url);
        let matched = self.pending.as_ref().is_some_and(|(p, u, cap)| {
            if *p != nav_ptr {
                return false;
            }
            match cap {
                Some(expected) => {
                    strip_capability_param(u.as_str()) == strip_capability_param(target)
                        && extract_capability_param(url).is_some_and(|got| {
                            constant_time_eq(expected.as_bytes(), got.as_bytes())
                        })
                }
                None => u.as_str() == target,
            }
        });
        if matched {
            self.pending = None;
            true
        } else {
            false
        }
    }
    /// The navigation committed, failed or was cancelled.
    pub fn clear(&mut self) {
        self.pending = None;
    }
    pub fn pending(&self) -> Option<&str> {
        self.pending.as_ref().map(|(_, u, _)| u.as_str())
    }
    pub fn pending_nav_ptr(&self) -> usize {
        self.pending.as_ref().map(|(p, _, _)| *p).unwrap_or(0)
    }
    pub fn pending_key(&self) -> Option<(usize, &str)> {
        self.pending.as_ref().map(|(p, u, _)| (*p, u.as_str()))
    }
}

/// Internal WebKit-specific provisional-start guard: if a host-initiated
/// `loadRequest:` produces zero navigation callbacks within this window
/// (a silent WebKit drop), release only `host_nav_in_flight` (the
/// fragment-suppression guard) so page `#fragment` navigations cannot stay
/// wedged. It never clears `host_loads` or `approval`, so a legitimate slow
/// host load (5, 6, 10, 30 s) still commits once WebKit calls back.
/// Desktop's Hermes Desktop never needs this. Internal only; no UI and no copy.
pub const HOST_NAV_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Decision for `decidePolicyForNavigationResponse:` (L6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseDecision {
    Allow,
    Download,
    Cancel,
}

/// Decides how to handle a navigation response. Fails closed (`Cancel`) when
/// `WKNavigationResponse.response` is `nil`; otherwise downloads attachments or
/// unrenderable MIME types (matching Hermes Desktop's guest, L6).
pub fn decide_response_action(
    has_response: bool,
    can_show_mime: bool,
    is_attachment: bool,
) -> ResponseDecision {
    if !has_response {
        ResponseDecision::Cancel
    } else if !can_show_mime || is_attachment {
        ResponseDecision::Download
    } else {
        ResponseDecision::Allow
    }
}

/// True when `url` is a non-empty, parsable local document URL (`file:` with a
/// non-root path and empty or `localhost` host, matching Desktop's
/// `fileURLToPath` in Hermes Desktop (`hardening.ts:604`) /
/// Hermes Desktop (`preview-file-scope.ts:53-61,163-172`), or `hermes-preview:` with
/// host and path). Rejects empty, whitespace-only, whitespace-padded,
/// unparsable, non-local `file:` hosts, and bare-scheme strings (`file://`,
/// `hermes-preview://`) so callers fail closed (M3 / W6).
pub(super) fn is_valid_local_source_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() != url.len()
        || url.bytes().any(|b| b < 0x20 || b == 0x7f)
        || !is_local_scheme(trimmed)
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    match parsed.scheme() {
        "file" => {
            let raw_auth_ok = trimmed.split_once("://").is_none_or(|(_, rest)| {
                rest.split(['/', '?', '#', '\\'])
                    .next()
                    .is_some_and(|a| !a.contains(['@', ':']))
            });
            raw_auth_ok
                && parsed.port().is_none()
                && parsed.path().len() > 1
                && parsed
                    .host_str()
                    .is_none_or(|h| h.is_empty() || h.eq_ignore_ascii_case("localhost"))
        }
        PREVIEW_SCHEME => {
            parsed.port().is_none()
                && parsed
                    .host_str()
                    .is_some_and(|h| !h.is_empty() && preview_token(trimmed) == Some(h))
                && parsed.path().len() > 1
        }
        _ => false,
    }
}

/// Whether a subframe navigation's previous target URL
/// (`targetFrame.request.URL`) taints the chain.
///
/// Shared `startURLSchemeTask:` approval handler used by both `macos.rs` and
/// `RecordingWebView` (B3). Fails closed when `main_doc_url` is empty or
/// mismatched, and requires a host-minted, provisionally confirmed single-use
/// capability token via [`HostNavTracker::take_approved_document_cap`].
pub fn handle_scheme_task_approval(
    host_nav: &mut HostNavTracker,
    main_doc_url: &str,
    url: &str,
    now: std::time::Instant,
) -> (bool, bool) {
    let main_doc_ok = scheme_task_main_doc_ok(main_doc_url, url);
    let main_frame = main_doc_ok && host_nav.take_approved_document_cap(url, now);
    (main_doc_ok, main_frame)
}

/// Shared `didReceiveServerRedirectForProvisionalNavigation:` handler used by
/// both `macos.rs` and `RecordingWebView` (B3).
pub fn handle_server_redirect(
    host_nav: &mut HostNavTracker,
    nav_ptr: usize,
    url: &str,
    bump_generation: impl FnOnce(),
) {
    bump_generation();
    host_nav.did_server_redirect(nav_ptr, url);
}

/// Shared `decidePolicyForNavigationAction:` block handler used by both
/// `macos.rs` and `RecordingWebView` (B3 / B4).
///
/// Does not clear `pending_server_redirect_navs`: WebKit's action callback
/// carries no `WKNavigation*`, so clearing all entries here would drop another
/// in-flight navigation's redirect tracking. Access control still relies on
/// `active_chain_non_local`, `tainted_nav_ptrs`, and `terminated_locked`; each
/// navigation's own pending-redirect entry is removed when WebKit ends it in
/// `did_commit_for`, `did_fail`, or `did_finish` (or on termination / reset).
pub fn handle_blocked_nav_action(
    host_nav: &mut HostNavTracker,
    main_frame: bool,
    from_host: bool,
    reason: &NavBlock,
) -> bool {
    let is_server_redirect =
        main_frame && *reason == NavBlock::FileNotAllowed && host_nav.has_pending_server_redirect();
    host_nav.decide_non_allow(from_host);
    is_server_redirect
}

/// Per WebKit source (`safari-7625.2.8.11-branch`, `d8d69da3`, matching
/// macOS 27.2 `26B8119` / WebKit `22625.2.8.11.9`):
/// - `WebFrameProxy::didCreateSubframe` (`WebFrameProxy.cpp:550-578`; line 567
///   passes `previousURL = std::nullopt`) leaves `FrameLoadState::m_url` empty
///   (`FrameLoadState.h:93`).
/// - `APIFrameInfo::request()` (`APIFrameInfo.h:54`) returns `m_data.request`,
///   populated by `WebFrame::info()` (`WebFrame.cpp:295-322`) using
///   `WebFrame::url()` (`WebFrame.cpp:854-865`, empty `{ }` when
///   `documentLoader` is null) and validated by `WebFrameProxy::getFrameInfo`
///   (`WebFrameProxy.cpp:664-667`).
/// - `-[WKFrameInfo request]` (`WKFrameInfo.mm:61-65`) calls
///   `_frameInfo->request().nsURLRequest(...)` and falls back at line 64 to
///   `[NSURLRequest requestWithURL:adoptNS([[NSURL alloc] initWithString:@""]).get()]`,
///   so a new iframe's initial load reports `""`.
/// - Committed `about:blank` / `about:srcdoc` iframes report
///   `"about:blank"` / `"about:srcdoc"` (`FrameLoadState.cpp:109`).
///
/// For those initial/blank values, the main frame's committed origin,
/// `sourceFrame`, `FilePin`, and `HostNavTracker` taint decide (matching
/// Desktop Hermes Desktop (`preview-file-scope.ts:22-41,163-172`)). Every other
/// non-local, whitespace-padded, malformed, or bare-scheme URL still fails
/// closed (M3 / W4).
pub fn subframe_target_prev_taints(target_is_main: Option<bool>, target_prev_url: &str) -> bool {
    if target_is_main != Some(false) {
        return false;
    }
    if matches!(target_prev_url, "" | "about:blank" | "about:srcdoc") {
        return false;
    }
    !is_valid_local_source_url(target_prev_url)
}

/// Like [`subframe_target_prev_taints`], failing closed when `targetFrame`
/// had a missing (`nil`) `request` or `URL` (`None`), distinguishing a
/// genuinely unknown target from WebKit's explicit empty `""` URL (W4).
pub fn subframe_target_prev_opt_taints(
    target_is_main: Option<bool>,
    target_prev_url: Option<&str>,
) -> bool {
    if target_is_main != Some(false) {
        return false;
    }
    match target_prev_url {
        None => true,
        Some(url) => subframe_target_prev_taints(target_is_main, url),
    }
}

/// Whether an allowed navigation action must bump `host_generation` so any
/// queued deferred `LoadFile` is cancelled (H1 / W2). A non-host main-frame
/// reload (same-URL or mismatched) always cancels a queued deferred load,
/// matching Hermes Desktop's `webContents.reload()` aborting pending navigations.
pub fn should_bump_host_generation_on_allow(
    committed_before: &str,
    url: &str,
    target_is_main: Option<bool>,
    consumed_host_load: bool,
    is_reload: bool,
) -> bool {
    target_is_main == Some(true)
        && (is_non_local_scheme(url)
            || (!consumed_host_load
                && (is_reload || !is_fragment_navigation(committed_before, url))))
}

/// Re-validates a queued deferred local re-pin at the moment it executes on
/// the main queue (H1). Fails closed if any event bumped the generation, the
/// chain is tainted or terminated, no local pin is committed, or `expected_path`
/// no longer resolves to the same canonical path and allowed root
/// (`expected_read_access`).
pub fn can_run_deferred_file_load(
    host_nav: &HostNavTracker,
    queued_generation: u64,
    current_generation: u64,
    gate: &FileGate,
    expected_path: &Path,
    expected_read_access: &Path,
    ctx: &FileScopeContext,
) -> bool {
    if current_generation != queued_generation {
        return false;
    }
    if host_nav.active_chain_non_local
        || !host_nav.tainted_nav_ptrs.is_empty()
        || host_nav.terminated_locked
    {
        return false;
    }
    if !is_valid_local_source_url(&host_nav.committed_url) || gate.pin().is_none() {
        return false;
    }
    let Ok(file_url) = url::Url::from_file_path(expected_path) else {
        return false;
    };
    let Some(real) = real_local_path(file_url.as_str(), ctx) else {
        return false;
    };
    if real != expected_path {
        return false;
    }
    let Some(pin) = file_pin_for(file_url.as_str(), ctx) else {
        return false;
    };
    pin.read_access() == expected_read_access
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_valid_local_source_url_rejects_controls_userinfo_ports_and_backslashes() {
        for good in [
            "file:///tmp/index.html",
            "file://localhost/tmp/index.html",
            "hermes-preview://tok/sec/index.html",
            "hermes-preview://tok/sec/",
        ] {
            assert!(is_valid_local_source_url(good), "{good:?}");
        }
        for bad in [
            "",
            "file://",
            "file:///",
            "file://evil.example/tmp/a",
            "file://user:pass@localhost/tmp/a",
            "file://@localhost/tmp/a",
            "file://localhost:80/tmp/a",
            "file:///tmp/a\r\nb",
            "file:///tmp/a\tb",
            "file:///tmp/a\0b",
            " file:///tmp/a",
            "hermes-preview://",
            "hermes-preview:///a",
            "hermes-preview://tok/",
            "hermes-preview://user:pass@tok/sec/a",
            "hermes-preview://@tok/sec/a",
            "hermes-preview://tok:80/sec/a",
            "hermes-preview://tok:/sec/a",
            "hermes-preview://tok\\sec/a",
            "hermes-preview://tok/sec/a\tb",
        ] {
            assert!(!is_valid_local_source_url(bad), "{bad:?}");
        }
    }
}
