//! Pure policy, portal-origin, IPC message, frame, and permission adapters for `WebKitGTK` 4.1.

use std::ffi::c_int;
use std::path::PathBuf;
use std::time::Instant;

use super::ffi::{NAV_TYPE_LINK_CLICKED, NAV_TYPE_RELOAD};
use crate::bridge::PORTAL_BRIDGE_HANDLER;
use crate::embed::PORTAL_EMBED_BRIDGE_HANDLER;
use crate::events::{
    MAX_INLINE_BRIDGE_BYTES, inline_preview_nav_block_reason, is_inline_preview_blank_url,
    is_inline_preview_handler, is_inline_preview_source_url,
};
use crate::policy::{self, NavDecision, NavRequest};

/// Isolated content world hosting the `_blank` handoff script and `hermesExternal` handler.
pub(super) const HANDOFF_WORLD: &str = "hermes-preview-guest";
/// Script message handler name registered exclusively inside [`HANDOFF_WORLD`].
pub(super) const EXTERNAL_HANDLER: &str = "hermesExternal";
/// Maximum accepted inbound bridge message payload size (4 MiB).
pub(super) const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Returns `true` for the embedded Portal bridge handler names.
pub(super) fn is_portal_bridge_handler(name: &str) -> bool {
    name == PORTAL_BRIDGE_HANDLER || name == PORTAL_EMBED_BRIDGE_HANDLER
}

/// Returns `true` when `url` starts with an `http:` or `https:` scheme.
pub(super) fn is_http_or_https(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        let s = scheme.trim();
        s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
    })
}

/// Parses `raw` into a canonical loopback `http://<host>:<port>` origin.
pub(super) fn canonical_portal_origin(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.trim() != raw || raw.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let port = parsed.port().filter(|&p| p != 0)?;
    let host = match parsed.host_str()? {
        "127.0.0.1" => "127.0.0.1",
        h if h.eq_ignore_ascii_case("localhost") => "localhost",
        _ => return None,
    };
    Some(format!("http://{host}:{port}"))
}

/// Returns `true` when `pinned` and `candidate` share the exact canonical loopback HTTP origin.
pub(super) fn is_allowed_portal_origin(pinned: &str, candidate: &str) -> bool {
    match (
        canonical_portal_origin(pinned),
        canonical_portal_origin(candidate),
    ) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    }
}

/// Deduplicates main-world bridge handler names while excluding [`EXTERNAL_HANDLER`],
/// empty names, and names containing NUL.
pub(super) fn filter_bridge_handlers(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        let name = entry.trim();
        if !name.is_empty()
            && !name.contains('\0')
            && name != EXTERNAL_HANDLER
            && !out.iter().any(|h| h == name)
        {
            out.push(name.to_owned());
        }
    }
    out
}

/// Maps a `WebKitNavigationAction` target frame name to `target_is_main` semantics:
/// `None` for `_blank`, `Some(true)` otherwise (including `_parent` and named targets).
///
/// `WebKitGTK` 4.1's `webkit_navigation_action_get_frame_name` reports only the HTML `target`
/// attribute (`NULL` for both default main-frame loads and anonymous subframes), not whether
/// the navigating frame is the main frame. Never downgrading non-`_blank` targets to
/// `Some(false)` fails closed so `_parent` or `window.name` targets cannot bypass top-level
/// `data:` (`TopLevelData`) or loopback `/api/*` (`LoopbackApi`) blocks.
pub(super) fn target_is_main_for_frame(frame_name: Option<&str>) -> Option<bool> {
    let trimmed = frame_name.map(str::trim).unwrap_or("");
    if trimmed.eq_ignore_ascii_case("_blank") {
        None
    } else {
        Some(true)
    }
}

const MAX_TRACKED_REDIRECT_KEYS: usize = 256;

/// Tracks synthetic monotonic main-frame navigation keys for `WebKitGTK` 4.1, which exposes no
/// per-navigation `WKNavigation*` handle.
#[derive(Clone, Debug, Default)]
pub(super) struct NavKeyTracker {
    seq: usize,
    redirect_keys: Vec<usize>,
}

impl NavKeyTracker {
    /// Returns the active main-frame key, initializing from `0` to `1` when unset.
    pub(super) fn current(&mut self) -> usize {
        if self.seq == 0 {
            self.seq = 1;
        }
        self.seq
    }

    /// Returns `(nav_key, previous_seq)` for a main-frame policy action.
    /// Reuses the current key on server redirects so multi-hop redirects never orphan entries in
    /// [`policy::HostNavTracker::tainted_nav_ptrs`] or `pending_server_redirect_navs`.
    pub(super) fn for_action(&mut self, is_redirect: bool) -> (usize, usize) {
        let prev = self.seq;
        if is_redirect {
            let key = self.current();
            self.record_redirect(key);
            (key, prev)
        } else {
            let next = self.seq.wrapping_add(1);
            let key = if next == 0 { 1 } else { next };
            self.seq = key;
            (key, prev)
        }
    }

    /// Restores the prior sequence number when a non-redirect action was silently cancelled
    /// (for example, a conflicting `#fragment` navigation while a host load is in flight).
    pub(super) fn restore(&mut self, prev: usize) {
        self.seq = prev;
    }

    /// Records `key` as holding a server redirect in [`policy::HostNavTracker`].
    pub(super) fn record_redirect(&mut self, key: usize) {
        if key != 0 && !self.redirect_keys.contains(&key) {
            if self.redirect_keys.len() >= MAX_TRACKED_REDIRECT_KEYS {
                self.redirect_keys.remove(0);
            }
            self.redirect_keys.push(key);
        }
    }

    /// Clears redirect tracking for a single policy-cancelled/blocked navigation `key` while
    /// preserving monotonic `active_chain_non_local` and `terminated_locked`.
    pub(super) fn clear_cancelled_redirect(
        &mut self,
        host_nav: &mut policy::HostNavTracker,
        key: usize,
    ) {
        if key == 0 {
            return;
        }
        let had = self.redirect_keys.contains(&key);
        self.redirect_keys.retain(|&k| k != key);
        if had {
            host_nav.did_fail(key);
        }
    }

    /// Drains any prior tracked redirect keys after a terminal main-frame event (`commit`,
    /// `finish`, or `fail`) for `ended_key`, since `WebKitGTK` 4.1 executes one main-frame load.
    pub(super) fn drain_ended_redirects(
        &mut self,
        host_nav: &mut policy::HostNavTracker,
        ended_key: usize,
    ) {
        let keys = std::mem::take(&mut self.redirect_keys);
        for key in keys {
            if key != ended_key && key != host_nav.host_nav_ptr {
                host_nav.did_fail(key);
            }
        }
    }

    /// Resets sequence and tracked redirect keys on view teardown.
    pub(super) fn reset(&mut self) {
        self.redirect_keys.clear();
        self.seq = 0;
    }
}

/// Clamps `estimated-load-progress` to `[0.0, 1.0]`, returning `0.0` for non-finite values.
pub(super) fn clamp_progress(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Returns `true` when a `Content-Disposition` header requests an attachment download.
pub(super) fn is_attachment_disposition(header: Option<&str>) -> bool {
    header.is_some_and(|v| {
        v.trim_start()
            .to_ascii_lowercase()
            .starts_with("attachment")
    })
}

/// Maps a `WebKitPermissionRequest` runtime `GType` name to a policy permission string.
pub(super) fn permission_name_from_gtype(type_name: &str) -> &'static str {
    match type_name {
        "WebKitGeolocationPermissionRequest" => "geolocation",
        "WebKitNotificationPermissionRequest" => "notifications",
        // User-media requests are refined via `user_media_permission_name`; fail closed here.
        "WebKitUserMediaPermissionRequest" => "videoCapture",
        "WebKitDeviceInfoPermissionRequest" => "device-info",
        "WebKitClipboardPermissionRequest" => "clipboard-read",
        "WebKitPointerLockPermissionRequest" => "pointerLock",
        "WebKitMediaKeySystemPermissionRequest" => "mediaKeySystem",
        "WebKitWebsiteDataAccessPermissionRequest" => "storage-access",
        "WebKitXRPermissionRequest" => "xr",
        _ => "unknown",
    }
}

/// Classifies a `WebKitUserMediaPermissionRequest` so only audio-only requests map to
/// `"audioCapture"`; video-only, audio+video, and display-capture fail closed.
pub(super) fn user_media_permission_name(
    for_audio: bool,
    for_video: bool,
    for_display: bool,
) -> &'static str {
    if for_display {
        "display-capture"
    } else if for_video {
        "videoCapture"
    } else if for_audio {
        "audioCapture"
    } else {
        "unknown"
    }
}

/// Validates and parses a JSON payload delivered on the isolated-world `hermesExternal` channel.
pub(super) fn parse_external_handoff(raw_json: &str) -> Option<String> {
    if raw_json.is_empty() || raw_json.len() > 16 * 1024 || raw_json.contains('\0') {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(raw_json).ok()?;
    let obj = val.as_object()?;
    let href = obj.get("href")?.as_str()?;
    let trusted = obj.get("trusted")?.as_bool()?;
    let button = obj.get("button")?.as_i64()?;
    let click = policy::GuestClick {
        button: Some(button),
        is_trusted: Some(trusted),
        target: policy::GuestTarget::Element {
            blank_anchor_href: Some(href),
        },
    };
    policy::blank_link_external_target(&click)
}

/// Validates raw UTF-8 bytes from a bridge `GBytes` buffer before allocating a Rust `String`.
/// Rejects empty payloads, payloads exceeding `max_bytes`, embedded NULs, and invalid UTF-8.
pub(super) fn decode_bridge_bytes(bytes: &[u8], max_bytes: usize) -> Option<String> {
    if bytes.is_empty() || bytes.len() > max_bytes || bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Verifies and strips the leading `<token>:` prefix added by the top-frame bridge guard script
/// using a constant-time comparison so opaque-origin subframes cannot spoof bridge messages.
pub(super) fn strip_bridge_token<'a>(raw: &'a str, expected_token: &str) -> Option<&'a str> {
    if expected_token.is_empty() {
        return None;
    }
    let (token, rest) = raw.split_once(':')?;
    policy::constant_time_eq(token.as_bytes(), expected_token.as_bytes()).then_some(rest)
}

/// Inputs for validating an inbound main-world bridge script message.
pub(super) struct BridgeMessageInput<'a> {
    pub(super) handler: &'a str,
    pub(super) payload: &'a str,
    pub(super) current_uri: &'a str,
    pub(super) committed_uri: &'a str,
    pub(super) is_portal: bool,
    pub(super) portal_origin: Option<&'a str>,
    pub(super) bridge_handlers: &'a [String],
}

/// Validates handler registration, payload bounds/NULs, and pinned portal origin.
pub(super) fn validate_bridge_message(input: &BridgeMessageInput<'_>) -> Option<String> {
    if input.handler == EXTERNAL_HANDLER
        || !input.bridge_handlers.iter().any(|h| h == input.handler)
    {
        return None;
    }
    if input.payload.is_empty()
        || input.payload.len() > MAX_BRIDGE_PAYLOAD_BYTES
        || input.payload.contains('\0')
    {
        return None;
    }
    if is_inline_preview_handler(input.handler)
        && (input.is_portal
            || input.payload.len() > MAX_INLINE_BRIDGE_BYTES
            || !is_inline_preview_source_url(input.current_uri)
            || !is_inline_preview_source_url(input.committed_uri))
    {
        return None;
    }
    if input.is_portal || is_portal_bridge_handler(input.handler) {
        let pinned = input.portal_origin?;
        if !is_allowed_portal_origin(pinned, input.current_uri)
            || !is_allowed_portal_origin(pinned, input.committed_uri)
        {
            return None;
        }
    }
    Some(input.payload.to_owned())
}

/// Browser-enforced navigation facts extracted from a `WebKitNavigationAction`.
pub(super) struct NavActionInput<'a> {
    pub(super) url: &'a str,
    pub(super) frame_name: Option<&'a str>,
    pub(super) nav_type: c_int,
    pub(super) is_user_gesture: bool,
    pub(super) is_redirect: bool,
    pub(super) is_portal: bool,
    pub(super) portal_origin: Option<&'a str>,
    pub(super) nav_key: usize,
    pub(super) now: Instant,
}

/// Pure policy verdict returned for a `POLICY_DECISION_NAVIGATION_ACTION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NavActionOutcome {
    Allow {
        bump_generation: bool,
    },
    Download,
    Cancel,
    OpenExternal(String),
    DenyPopup {
        origin: String,
    },
    Block {
        url: String,
        reason: policy::NavBlock,
        kind: policy::NavBlockKind,
    },
    DeferredFile {
        path: PathBuf,
        read_access: PathBuf,
        suffix: String,
    },
}

/// Tightens a navigation outcome when the view is a restricted inline preview
/// (or has `allow_local_file_scheme` disabled).
///
/// Because `WebKitGTK` 4.1 omits `isMainFrame` on `WebKitNavigationAction`,
/// non-`_blank` navigations fail closed to `about:blank` only.
pub(super) fn enforce_inline_preview_outcome(
    outcome: NavActionOutcome,
    url: &str,
    frame_name: Option<&str>,
    allow_local_file_scheme: bool,
) -> NavActionOutcome {
    if !allow_local_file_scheme && matches!(outcome, NavActionOutcome::DeferredFile { .. }) {
        return NavActionOutcome::Block {
            url: policy::describe_denied_url(url),
            reason: policy::NavBlock::FileNotAllowed,
            kind: policy::NavBlockKind::NavigationDenied,
        };
    }
    if target_is_main_for_frame(frame_name).is_none() {
        return NavActionOutcome::DenyPopup {
            origin: policy::describe_denied_url(url),
        };
    }
    match outcome {
        NavActionOutcome::Allow { .. } if is_inline_preview_blank_url(url) => outcome,
        NavActionOutcome::Cancel
        | NavActionOutcome::DenyPopup { .. }
        | NavActionOutcome::Block { .. } => outcome,
        NavActionOutcome::Allow { .. }
        | NavActionOutcome::Download
        | NavActionOutcome::OpenExternal(_)
        | NavActionOutcome::DeferredFile { .. } => NavActionOutcome::Block {
            url: policy::describe_denied_url(url),
            reason: inline_preview_nav_block_reason(url),
            kind: policy::NavBlockKind::NavigationDenied,
        },
    }
}

/// Evaluates a navigation action against [`policy::decide_navigation_in_chain`] and portal rules.
#[cfg(test)]
pub(super) fn evaluate_navigation_action(
    input: &NavActionInput<'_>,
    host_nav: &mut policy::HostNavTracker,
    gate: &policy::FileGate,
    file_scope: &policy::FileScopeContext,
    bump_on_redirect: impl FnOnce(),
) -> NavActionOutcome {
    evaluate_navigation_action_with_block(
        input,
        host_nav,
        gate,
        file_scope,
        false,
        bump_on_redirect,
    )
}

/// Evaluates a navigation action, additionally denying `Allow`/`Download` when
/// `blocked_navigation` is `true`.
pub(super) fn evaluate_navigation_action_with_block(
    input: &NavActionInput<'_>,
    host_nav: &mut policy::HostNavTracker,
    gate: &policy::FileGate,
    file_scope: &policy::FileScopeContext,
    blocked_navigation: bool,
    bump_on_redirect: impl FnOnce(),
) -> NavActionOutcome {
    let target_is_main = target_is_main_for_frame(input.frame_name);
    let main_frame = target_is_main.unwrap_or(true);
    if target_is_main == Some(true) && input.is_redirect {
        policy::handle_server_redirect(host_nav, input.nav_key, input.url, bump_on_redirect);
    }
    let consumed = target_is_main == Some(true)
        && host_nav.tainted_nav_ptrs.is_empty()
        && host_nav.matches_host_load_cap(input.url, input.now);
    let from_host = policy::from_host_for_action(consumed, false);
    let chain_tainted = if consumed {
        !host_nav.tainted_nav_ptrs.is_empty()
    } else {
        host_nav.is_chain_tainted(&host_nav.committed_url, from_host)
    };
    let req = NavRequest {
        url: input.url,
        main_frame,
        from_host,
        download: false,
    };
    let decision = policy::apply_blocked_origin(
        policy::resolve_target_decision(
            policy::decide_navigation_in_chain(&req, gate, file_scope, chain_tainted),
            target_is_main,
        ),
        blocked_navigation,
    );

    if input.is_portal {
        if is_http_or_https(input.url) {
            let allowed_origin = input
                .portal_origin
                .is_some_and(|o| is_allowed_portal_origin(o, input.url));
            if !allowed_origin {
                let had_redirect = input.is_redirect || host_nav.has_pending_server_redirect();
                host_nav.decide_non_allow(from_host);
                let trimmed = input.url.trim();
                if input.portal_origin.is_some()
                    && target_is_main == Some(true)
                    && !had_redirect
                    && input.is_user_gesture
                    && input.nav_type == NAV_TYPE_LINK_CLICKED
                    && policy::admit_external_url(trimmed)
                {
                    return NavActionOutcome::OpenExternal(trimmed.to_owned());
                }
                return NavActionOutcome::Block {
                    url: gate.display_url(input.url),
                    reason: policy::NavBlock::ExternalProtocol,
                    kind: policy::NavBlockKind::NavigationDenied,
                };
            }
        } else if !input.url.trim().eq_ignore_ascii_case("about:blank")
            && !matches!(decision, NavDecision::Block(_))
        {
            // Deny opaque-origin non-`http(s)` schemes (`data:`, `blob:`, `about:srcdoc`) in
            // Portal frames so they cannot load alongside the pinned Portal view.
            host_nav.decide_non_allow(from_host);
            return NavActionOutcome::Block {
                url: gate.display_url(input.url),
                reason: policy::NavBlock::ExternalProtocol,
                kind: policy::NavBlockKind::NavigationDenied,
            };
        }
    }

    match decision {
        NavDecision::Allow => {
            if target_is_main.is_none() {
                host_nav.decide_non_allow(from_host);
                return NavActionOutcome::DenyPopup {
                    origin: policy::describe_denied_url(input.url),
                };
            }
            let is_reload = input.nav_type == NAV_TYPE_RELOAD;
            let before = host_nav.committed_url.clone();
            let ok = host_nav.decide_allow(
                input.url,
                target_is_main,
                from_host,
                consumed,
                is_reload,
                input.now,
            );
            if !ok {
                return NavActionOutcome::Cancel;
            }
            if consumed {
                host_nav.finish_load_request(input.nav_key);
                host_nav.did_start_provisional(input.nav_key);
            }
            let bump_generation = policy::should_bump_host_generation_on_allow(
                &before,
                input.url,
                target_is_main,
                consumed,
                is_reload,
            );
            NavActionOutcome::Allow { bump_generation }
        }
        NavDecision::Download => {
            host_nav.decide_non_allow(from_host);
            NavActionOutcome::Download
        }
        NavDecision::Block(reason) => {
            let is_r = policy::handle_blocked_nav_action(host_nav, main_frame, from_host, &reason);
            if target_is_main.is_none() && reason == policy::NavBlock::FileNotAllowed {
                NavActionOutcome::DenyPopup {
                    origin: policy::describe_denied_url(input.url),
                }
            } else {
                NavActionOutcome::Block {
                    url: gate.display_url(input.url),
                    kind: policy::nav_block_kind(&reason, main_frame, is_r, chain_tainted),
                    reason,
                }
            }
        }
        NavDecision::LoadFile {
            path,
            read_access,
            suffix,
        } => {
            if target_is_main == Some(true) {
                NavActionOutcome::DeferredFile {
                    path,
                    read_access,
                    suffix,
                }
            } else {
                NavActionOutcome::DenyPopup {
                    origin: policy::describe_denied_url(input.url),
                }
            }
        }
    }
}

#[cfg(test)]
mod block_tests {
    use super::*;

    #[test]
    fn blocked_navigation_denies_in_page_and_redirect_http_loads() {
        let mut host_nav = policy::HostNavTracker::default();
        let gate = policy::FileGate::default();
        let scope = policy::FileScopeContext::default();
        let input = NavActionInput {
            url: "http://127.0.0.1:41937/app",
            frame_name: None,
            nav_type: 0,
            is_user_gesture: false,
            is_redirect: true,
            is_portal: false,
            portal_origin: None,
            nav_key: 1,
            now: Instant::now(),
        };
        let out = evaluate_navigation_action_with_block(
            &input,
            &mut host_nav,
            &gate,
            &scope,
            true,
            || {},
        );
        assert_eq!(
            out,
            NavActionOutcome::Block {
                url: "http://127.0.0.1:41937/app".into(),
                reason: policy::NavBlock::LoopbackApi,
                kind: policy::NavBlockKind::NavigationDenied,
            }
        );
    }
}
