//! Security rules for the embedded preview browser, ported from Hermes Desktop.
//!
//! Every rule is a pure function so both the macOS `WKWebView` delegates and
//! [`crate::RecordingWebView`] enforce identical decisions.

use std::sync::atomic::{AtomicBool, Ordering};

mod approval;
mod download;
mod file_scope;
mod host_nav;
mod navigation;
mod partition;
mod permissions;
mod redact;
mod scheme;
mod stream;

static F12_BLOCKED: AtomicBool = AtomicBool::new(false);

/// "Disable F12 DevTools": only WebView2 opens its tools on that key.
pub fn set_f12_blocked(blocked: bool) {
    F12_BLOCKED.store(blocked, Ordering::Relaxed);
}

/// Whether F12 is kept from opening developer tools.
pub fn f12_blocked() -> bool {
    F12_BLOCKED.load(Ordering::Relaxed)
}

pub use approval::{
    DocumentApproval, HOST_NAV_TIMEOUT, ResponseDecision, can_run_deferred_file_load,
    decide_response_action, handle_blocked_nav_action, handle_scheme_task_approval,
    handle_server_redirect, should_bump_host_generation_on_allow, subframe_target_prev_opt_taints,
    subframe_target_prev_taints,
};
pub use download::{DownloadPlan, download_plan, extension_for_mime_type};
pub use file_scope::{
    FilePin, FileScopeContext, PathStyle, file_pin_for, file_verdict, real_local_path,
    requested_local_path, sensitive_file_block_reason,
};
pub use host_nav::HostNavTracker;
pub use navigation::{
    ERR_UNSAFE_REDIRECT, HostLoads, NavBlock, NavBlockKind, NavDecision, NavRequest,
    PREVIEW_CAP_PARAM, apply_blocked_origin, constant_time_eq, decide_navigation,
    decide_navigation_in_chain, extract_capability_param, from_host_for_action, is_local_scheme,
    is_non_local_scheme, mint_capability_token, nav_block_kind, resolve_target_decision,
    scheme_task_main_doc_ok, strip_capability_param, url_suffix, with_capability_param,
};
pub use partition::{
    PREVIEW_GUEST_PARTITION, data_store_identifier, is_preview_partition, normalize_profile_key,
    partition_for_profile,
};
pub use permissions::{
    BLANK_LINK_HANDOFF_SCRIPT, GuestClick, GuestTarget, HANDOFF_MAIN_FRAME_ONLY,
    INSPECTABLE_BY_DEFAULT, PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT, PRINT_GUARD_SCRIPT,
    PermissionPolicy, UrlTarget, WEB_PERMISSIONS, WindowOpenDecision, admit_external_url,
    allow_only_permissions, blank_link_external_target, denied_web_permissions,
    deny_all_permissions, describe_denied_url, guest_external_handoff, is_permission_allowed,
    is_permission_allowed_for_view, is_portal_permission_allowed, permission_deny_script,
    portal_denied_web_permissions, portal_permission_deny_script, portal_permission_policy,
    preview_http_url_target, preview_permission_policy, window_open_decision,
};
pub use redact::{
    fragment_conflicts_with_host_load, is_fragment_navigation, records_document_approval,
    redact_trace_suffix, redact_trace_url_with, same_url_without_fragment, without_fragment,
};
pub use scheme::{
    FileGate, InstallKeyFile, OPEN_NOFOLLOW_NONBLOCK, PREVIEW_SCHEME, PinOrigin,
    REDACTED_PREVIEW_URL, install_key_once, key_open_options, load_or_create_install_key,
    origin_token_for_key, preview_request_path, preview_token, read_install_key_file,
};
pub use stream::{
    ByteRange, FileStream, OPEN_RANGE_CHUNK, PREVIEW_CSP, PREVIEW_REFERRER_POLICY, PreviewBody,
    PreviewResponse, PreviewServed, directory_listing_html, file_load_allowed, mime_for_path,
    open_preview_response, parse_range,
};
