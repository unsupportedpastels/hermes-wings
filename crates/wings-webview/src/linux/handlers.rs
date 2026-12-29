//! `WebKitGTK` 4.1 GObject signal callbacks for policy, navigation, permissions, and IPC.

use std::ffi::{c_char, c_int};
use std::ptr;
use std::rc::{Rc, Weak};
use std::time::Instant;

use super::Shared;
use super::adapter::{
    BridgeMessageInput, EXTERNAL_HANDLER, MAX_BRIDGE_PAYLOAD_BYTES, NavActionInput,
    NavActionOutcome, clamp_progress, enforce_inline_preview_outcome,
    evaluate_navigation_action_with_block, is_allowed_portal_origin, is_attachment_disposition,
    parse_external_handoff, permission_name_from_gtype, strip_bridge_token,
    target_is_main_for_frame, user_media_permission_name, validate_bridge_message,
};
use super::dialogs::on_download_started;
use super::ffi::{
    GError, LOAD_COMMITTED, LOAD_FINISHED, LOAD_REDIRECTED, LOAD_STARTED, OpaquePtr,
    POLICY_DECISION_NAVIGATION_ACTION, POLICY_DECISION_NEW_WINDOW_ACTION, POLICY_DECISION_RESPONSE,
    WebKitApi, connect_signal, cstr_to_opt_string, cstr_to_string, g_type_name_of, guarded,
    load_api, take_gstring,
};
use super::inline_preview::on_inline_download_started;
use super::scripts::{clear_jsc_exception, read_jsc_bridge_string};
use crate::events::{BrowserEvent, MAX_INLINE_BRIDGE_BYTES, NavState, is_inline_preview_handler};
use crate::policy;

/// Upgrades a `Box<Weak<Shared>>` GObject callback payload only while the view is still alive.
///
/// # Safety
/// `user_data` must be null or a valid pointer to a live `Box<Weak<Shared>>` owned by GLib.
// SAFETY: Caller passes null or a live `Box<Weak<Shared>>` owned by GLib until destroy notify.
pub(super) unsafe fn upgrade_alive(user_data: OpaquePtr) -> Option<Rc<Shared>> {
    if user_data.is_null() {
        return None;
    }
    // SAFETY: `user_data` is a `Box<Weak<Shared>>` kept alive until GLib runs its destroy notifier.
    unsafe { &*user_data.cast::<Weak<Shared>>() }
        .upgrade()
        .filter(|s| s.alive.get())
}

/// Upgrades a `Box<Weak<Shared>>` even after `alive` flips to `false` (for teardown callbacks).
///
/// # Safety
/// `user_data` must be null or a valid pointer to a live `Box<Weak<Shared>>` owned by GLib.
// SAFETY: Caller passes null or a live `Box<Weak<Shared>>` owned by GLib until destroy notify.
pub(super) unsafe fn upgrade_weak(user_data: OpaquePtr) -> Option<Rc<Shared>> {
    if user_data.is_null() {
        return None;
    }
    // SAFETY: `user_data` is a `Box<Weak<Shared>>` kept alive until GLib runs its destroy notifier.
    unsafe { &*user_data.cast::<Weak<Shared>>() }.upgrade()
}

/// Reads current navigation chrome state from a live `WebKitWebView*`.
///
/// # Safety
/// `webview` must be null or a live `WebKitWebView*` on the GTK main thread.
// SAFETY: Caller passes null or a live `WebKitWebView*` on the GTK main thread.
pub(super) unsafe fn read_nav_state(shared: &Shared, webview: OpaquePtr) -> NavState {
    if webview.is_null() {
        return shared.nav.borrow().clone();
    }
    let api = shared.api;
    // SAFETY: `webview` is verified non-null and live on the GTK main thread.
    unsafe {
        let raw_url = cstr_to_string((api.webkit_web_view_get_uri)(webview));
        let title = cstr_to_string((api.webkit_web_view_get_title)(webview));
        let can_go_back = (api.webkit_web_view_can_go_back)(webview) != 0;
        let can_go_forward = (api.webkit_web_view_can_go_forward)(webview) != 0;
        let loading = (api.webkit_web_view_is_loading)(webview) != 0;
        let progress = clamp_progress((api.webkit_web_view_get_estimated_load_progress)(webview));
        NavState {
            url: shared.gate.borrow().display_url(&raw_url),
            title,
            can_go_back,
            can_go_forward,
            loading,
            progress,
        }
    }
}

// SAFETY: `action` must be null or a live `WebKitNavigationAction*` on the GTK main thread.
unsafe fn action_uri(api: &WebKitApi, action: OpaquePtr) -> String {
    if action.is_null() {
        return String::new();
    }
    // SAFETY: `action` is non-null; `get_request` and `get_uri` return borrowed pointers.
    unsafe {
        let req = (api.webkit_navigation_action_get_request)(action);
        if req.is_null() {
            String::new()
        } else {
            cstr_to_string((api.webkit_uri_request_get_uri)(req))
        }
    }
}

fn handle_navigation_action(shared: &Rc<Shared>, decision: OpaquePtr) -> bool {
    let api = shared.api;
    // SAFETY: `decision` is a live `WebKitNavigationPolicyDecision*`.
    let action = unsafe { (api.webkit_navigation_policy_decision_get_navigation_action)(decision) };
    if action.is_null() {
        return false;
    }
    // SAFETY: `action` is non-null and live for this callback.
    let (url, frame_name, nav_type, is_user_gesture, is_redirect) = unsafe {
        (
            action_uri(api, action),
            cstr_to_opt_string((api.webkit_navigation_action_get_frame_name)(action)),
            (api.webkit_navigation_action_get_navigation_type)(action),
            (api.webkit_navigation_action_is_user_gesture)(action) != 0,
            (api.webkit_navigation_action_is_redirect)(action) != 0,
        )
    };
    let pinned = shared.portal_origin.borrow().clone();
    let gate = shared.gate.borrow().clone();
    let is_main = target_is_main_for_frame(frame_name.as_deref()) == Some(true);
    let (nav_key, prev_seq) = if is_main {
        shared.nav_keys.borrow_mut().for_action(is_redirect)
    } else {
        (0, 0)
    };
    let input = NavActionInput {
        url: &url,
        frame_name: frame_name.as_deref(),
        nav_type,
        is_user_gesture,
        is_redirect,
        is_portal: shared.is_portal,
        portal_origin: pinned.as_deref(),
        nav_key,
        now: Instant::now(),
    };
    let blocked_navigation = shared.host.blocks_navigation(&url);
    let mut outcome = evaluate_navigation_action_with_block(
        &input,
        &mut shared.host_nav.borrow_mut(),
        &gate,
        &shared.host.file_scope,
        blocked_navigation,
        || shared.bump_host_generation(),
    );
    if shared.is_inline_preview {
        outcome = enforce_inline_preview_outcome(
            outcome,
            &url,
            frame_name.as_deref(),
            shared.allow_local_file_scheme,
        );
    } else if !shared.allow_local_file_scheme
        && matches!(outcome, NavActionOutcome::DeferredFile { .. })
    {
        outcome = NavActionOutcome::Block {
            url: policy::describe_denied_url(&url),
            reason: policy::NavBlock::FileNotAllowed,
            kind: policy::NavBlockKind::NavigationDenied,
        };
    }
    if is_main {
        if matches!(outcome, NavActionOutcome::Cancel) && !is_redirect {
            shared.nav_keys.borrow_mut().restore(prev_seq);
        } else if is_redirect && !matches!(outcome, NavActionOutcome::Allow { .. }) {
            let mut hn = shared.host_nav.borrow_mut();
            shared
                .nav_keys
                .borrow_mut()
                .clear_cancelled_redirect(&mut hn, nav_key);
        }
    }
    match outcome {
        NavActionOutcome::Allow { bump_generation } => {
            if bump_generation {
                shared.bump_host_generation();
            }
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_use)(decision) };
        }
        NavActionOutcome::Download => {
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_download)(decision) };
        }
        NavActionOutcome::Cancel => {
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_ignore)(decision) };
        }
        NavActionOutcome::OpenExternal(ext) => {
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_ignore)(decision) };
            shared.open_external(&ext);
            shared.emit(BrowserEvent::OpenedExternally { url: ext });
        }
        NavActionOutcome::DenyPopup { origin } => {
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_ignore)(decision) };
            shared.emit(BrowserEvent::PopupDenied { origin });
        }
        NavActionOutcome::Block { url, reason, kind } => {
            // SAFETY: `decision` is live and decided once.
            unsafe { (api.webkit_policy_decision_ignore)(decision) };
            shared.emit(BrowserEvent::NavigationBlocked { url, reason, kind });
        }
        NavActionOutcome::DeferredFile {
            path,
            read_access,
            suffix,
        } => {
            // SAFETY: `decision` is live and decided once before scheduling the re-pin.
            unsafe { (api.webkit_policy_decision_ignore)(decision) };
            shared.schedule_deferred_file_load(path, read_access, suffix);
        }
    }
    true
}

fn handle_response_policy(api: &WebKitApi, decision: OpaquePtr, deny_downloads: bool) {
    // SAFETY: `decision` is a live `WebKitResponsePolicyDecision*`.
    let (has_resp, can_show, attachment) = unsafe {
        let resp = (api.webkit_response_policy_decision_get_response)(decision);
        let can_show = (api.webkit_response_policy_decision_is_mime_type_supported)(decision) != 0;
        let cd = if resp.is_null() {
            None
        } else {
            let hdrs = (api.webkit_uri_response_get_http_headers)(resp);
            if hdrs.is_null() {
                None
            } else {
                cstr_to_opt_string((api.soup_message_headers_get_one)(
                    hdrs,
                    c"Content-Disposition".as_ptr(),
                ))
            }
        };
        (
            !resp.is_null(),
            can_show,
            is_attachment_disposition(cd.as_deref()),
        )
    };
    // SAFETY: `decision` is live and decided once here.
    unsafe {
        match policy::decide_response_action(has_resp, can_show, attachment) {
            policy::ResponseDecision::Cancel => (api.webkit_policy_decision_ignore)(decision),
            policy::ResponseDecision::Download if deny_downloads => {
                (api.webkit_policy_decision_ignore)(decision)
            }
            policy::ResponseDecision::Download => (api.webkit_policy_decision_download)(decision),
            policy::ResponseDecision::Allow => (api.webkit_policy_decision_use)(decision),
        }
    }
}

extern "C" fn on_decide_policy(
    _webview: OpaquePtr,
    decision: OpaquePtr,
    decision_type: c_int,
    user_data: OpaquePtr,
) -> c_int {
    if decision.is_null() {
        return 1;
    }
    let handled = guarded(false, || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return false;
        };
        let api = shared.api;
        match decision_type {
            POLICY_DECISION_NEW_WINDOW_ACTION => {
                // SAFETY: `decision` is a live `WebKitNavigationPolicyDecision*`.
                let url = unsafe {
                    (api.webkit_policy_decision_ignore)(decision);
                    let action =
                        (api.webkit_navigation_policy_decision_get_navigation_action)(decision);
                    action_uri(api, action)
                };
                shared.emit(BrowserEvent::PopupDenied {
                    origin: policy::describe_denied_url(&url),
                });
                true
            }
            POLICY_DECISION_RESPONSE => {
                handle_response_policy(api, decision, shared.is_inline_preview);
                true
            }
            POLICY_DECISION_NAVIGATION_ACTION => handle_navigation_action(&shared, decision),
            _ => false,
        }
    });
    if !handled && let Ok(api) = load_api() {
        // SAFETY: Fail closed on unknown policy decision types, teardown, or panics.
        unsafe { (api.webkit_policy_decision_ignore)(decision) };
    }
    1
}

extern "C" fn on_create(_webview: OpaquePtr, action: OpaquePtr, user_data: OpaquePtr) -> OpaquePtr {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_alive(user_data) } {
            // SAFETY: `action` is null or a live `WebKitNavigationAction*`.
            let url = unsafe { action_uri(shared.api, action) };
            let log = |origin: &str| {
                shared.emit(BrowserEvent::PopupDenied {
                    origin: origin.to_owned(),
                });
            };
            let policy::WindowOpenDecision::Deny = policy::window_open_decision(&url, Some(&log));
        }
    });
    ptr::null_mut()
}

extern "C" fn on_permission_request(
    webview: OpaquePtr,
    request: OpaquePtr,
    user_data: OpaquePtr,
) -> c_int {
    if request.is_null() {
        return 1;
    }
    let decided = guarded(false, || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return false;
        };
        let api = shared.api;
        // SAFETY: `request` is a live `WebKitPermissionRequest*` GTypeInstance.
        let type_name = unsafe { g_type_name_of(api, request) };
        let name = if type_name == "WebKitUserMediaPermissionRequest" {
            // SAFETY: `request` is a live `WebKitUserMediaPermissionRequest*` on the GTK main thread.
            let (audio, video, display) = unsafe {
                (
                    (api.webkit_user_media_permission_is_for_audio_device)(request) != 0,
                    (api.webkit_user_media_permission_is_for_video_device)(request) != 0,
                    (api.webkit_user_media_permission_is_for_display_device)(request) != 0,
                )
            };
            user_media_permission_name(audio, video, display)
        } else {
            permission_name_from_gtype(&type_name)
        };
        let uri = if webview.is_null() {
            String::new()
        } else {
            // SAFETY: `webview` is a live `WebKitWebView*` on the GTK main thread.
            unsafe { cstr_to_string((api.webkit_web_view_get_uri)(webview)) }
        };
        let origin_ok = shared
            .portal_origin
            .borrow()
            .as_deref()
            .is_some_and(|p| is_allowed_portal_origin(p, &uri));
        let allowed = policy::is_permission_allowed_for_view(
            shared.is_portal,
            shared.is_inline_preview,
            origin_ok,
            name,
        );
        // SAFETY: `request` is live and answered once on the GTK main thread.
        unsafe {
            if allowed {
                (api.webkit_permission_request_allow)(request);
            } else {
                (api.webkit_permission_request_deny)(request);
            }
        }
        shared.emit(BrowserEvent::Permission {
            permission: name.to_owned(),
            allowed,
        });
        true
    });
    if !decided && let Ok(api) = load_api() {
        // SAFETY: Fail closed if `Shared` was dropped or callback panicked.
        unsafe { (api.webkit_permission_request_deny)(request) };
    }
    1
}

extern "C" fn on_script_dialog(
    _webview: OpaquePtr,
    dialog: OpaquePtr,
    _user_data: OpaquePtr,
) -> c_int {
    guarded((), || {
        if !dialog.is_null()
            && let Ok(api) = load_api()
        {
            // SAFETY: Denies/closes default JS modal dialogs on the GTK main thread.
            unsafe { (api.webkit_script_dialog_close)(dialog) };
        }
    });
    1
}

extern "C" fn on_print(_webview: OpaquePtr, _print_op: OpaquePtr, user_data: OpaquePtr) -> c_int {
    let allow = guarded(false, || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        unsafe { upgrade_alive(user_data) }.is_some_and(|s| s.is_portal && !s.is_inline_preview)
    });
    c_int::from(!allow)
}

extern "C" fn on_host_destroy(_widget: OpaquePtr, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_weak(user_data) } {
            shared.alive.set(false);
            shared.host_destroyed.set(true);
            shared.webview.set(ptr::null_mut());
            shared.cancel_deferred_file_load();
        }
    });
}

extern "C" fn on_webview_destroy(_widget: OpaquePtr, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_weak(user_data) } {
            shared.alive.set(false);
            shared.webview_destroyed.set(true);
            shared.webview.set(ptr::null_mut());
            shared.cancel_deferred_file_load();
        }
    });
}

extern "C" fn on_load_changed(webview: OpaquePtr, load_event: c_int, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return;
        };
        let api = shared.api;
        let key = shared.current_nav_key();
        let url = if webview.is_null() {
            String::new()
        } else {
            // SAFETY: `webview` is verified non-null and live during `load-changed`.
            unsafe { cstr_to_string((api.webkit_web_view_get_uri)(webview)) }
        };
        match load_event {
            LOAD_STARTED => {
                shared.host_nav.borrow_mut().did_start_provisional(key);
            }
            LOAD_REDIRECTED => {
                shared.nav_keys.borrow_mut().record_redirect(key);
                policy::handle_server_redirect(
                    &mut shared.host_nav.borrow_mut(),
                    key,
                    &url,
                    || {
                        shared.bump_host_generation();
                    },
                );
            }
            LOAD_COMMITTED => {
                let stored = policy::strip_capability_param(&url);
                shared.bump_host_generation();
                shared
                    .gate
                    .borrow_mut()
                    .did_navigate(&stored, &shared.host.file_scope);
                let mut hn = shared.host_nav.borrow_mut();
                hn.did_commit_for(key, stored);
                shared
                    .nav_keys
                    .borrow_mut()
                    .drain_ended_redirects(&mut hn, key);
            }
            LOAD_FINISHED => {
                let mut hn = shared.host_nav.borrow_mut();
                hn.did_finish(key, Instant::now());
                shared
                    .nav_keys
                    .borrow_mut()
                    .drain_ended_redirects(&mut hn, key);
            }
            _ => {}
        }
        shared.refresh_nav(webview);
    });
}

extern "C" fn on_load_failed(
    webview: OpaquePtr,
    _load_event: c_int,
    _failing_uri: *const c_char,
    _error: *const GError,
    user_data: OpaquePtr,
) -> c_int {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_alive(user_data) } {
            let key = shared.current_nav_key();
            {
                let mut hn = shared.host_nav.borrow_mut();
                hn.did_fail(key);
                shared
                    .nav_keys
                    .borrow_mut()
                    .drain_ended_redirects(&mut hn, key);
            }
            shared.refresh_nav(webview);
        }
    });
    0
}

extern "C" fn on_web_process_terminated(webview: OpaquePtr, _reason: c_int, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_alive(user_data) } {
            shared.bump_host_generation();
            shared.gate.borrow_mut().clear_pin();
            shared.host_nav.borrow_mut().web_content_terminated();
            shared.refresh_nav(webview);
        }
    });
}

extern "C" fn on_notify_nav(webview: OpaquePtr, _pspec: OpaquePtr, user_data: OpaquePtr) {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        if let Some(shared) = unsafe { upgrade_alive(user_data) } {
            shared.refresh_nav(webview);
        }
    });
}

extern "C" fn on_external_message(_ucm: OpaquePtr, js_result: OpaquePtr, user_data: OpaquePtr) {
    guarded((), || {
        if js_result.is_null() {
            return;
        }
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` registered via `connect_signal`.
        let Some(shared) = (unsafe { upgrade_alive(user_data) }) else {
            return;
        };
        let api = shared.api;
        // SAFETY: `js_result` is borrowed (transfer-none) in `WebKitGTK` 4.1; `jsc_value_to_json`
        // returns null and sets a JSC exception on failure (cleared before returning).
        let json = unsafe {
            let val = (api.webkit_javascript_result_get_js_value)(js_result);
            if val.is_null() {
                return;
            }
            let ptr = (api.jsc_value_to_json)(val, 0);
            if ptr.is_null() {
                clear_jsc_exception(api, val);
                return;
            }
            take_gstring(api, ptr)
        };
        if let Some(url) = parse_external_handoff(&json) {
            shared.open_external(&url);
            shared.emit(BrowserEvent::OpenedExternally { url });
        }
    });
}

/// Callback payload owned by GObject for `script-message-received::<handler>` signals.
pub(super) struct BridgeSignalCtx {
    pub(super) weak: Weak<Shared>,
    pub(super) handler: String,
}

/// Main-world `script-message-received::<handler>` callback enforcing bounded string payloads,
/// embedded-NUL rejection, top-frame capability token verification, and pinned portal origin.
pub(super) extern "C" fn on_bridge_message(
    _ucm: OpaquePtr,
    js_result: OpaquePtr,
    user_data: OpaquePtr,
) {
    guarded((), || {
        if js_result.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` is a `Box<BridgeSignalCtx>` owned by GObject until `drop_box_closure`.
        let ctx = unsafe { &*user_data.cast::<BridgeSignalCtx>() };
        let Some(shared) = ctx.weak.upgrade().filter(|s| s.alive.get()) else {
            return;
        };
        let api = shared.api;
        let payload_cap = if is_inline_preview_handler(&ctx.handler) {
            MAX_INLINE_BRIDGE_BYTES
        } else {
            MAX_BRIDGE_PAYLOAD_BYTES
        };
        let max_raw = payload_cap
            .saturating_add(shared.bridge_token.len())
            .saturating_add(1);
        // SAFETY: `js_result` is borrowed in `WebKitGTK` 4.1; read via `jsc_value_to_string_as_bytes`
        // after checking UTF-16 `length` so NULs and oversized payloads are rejected before copying.
        let Some(raw) = (unsafe {
            let val = (api.webkit_javascript_result_get_js_value)(js_result);
            read_jsc_bridge_string(api, val, max_raw)
        }) else {
            return;
        };
        let Some(payload) = strip_bridge_token(&raw, &shared.bridge_token) else {
            return;
        };
        let webview = shared.live_webview();
        let current_uri = if webview.is_null() {
            String::new()
        } else {
            // SAFETY: `webview` is verified non-null and live on the GTK main thread.
            unsafe { cstr_to_string((api.webkit_web_view_get_uri)(webview)) }
        };
        let committed_uri = shared.host_nav.borrow().committed_url.clone();
        let pinned = shared.portal_origin.borrow().clone();
        let validated = validate_bridge_message(&BridgeMessageInput {
            handler: &ctx.handler,
            payload,
            current_uri: &current_uri,
            committed_uri: &committed_uri,
            is_portal: shared.is_portal,
            portal_origin: pinned.as_deref(),
            bridge_handlers: &shared.bridge_handlers,
        });
        if let Some(payload) = validated {
            shared.emit(BrowserEvent::BridgeMessage {
                handler: ctx.handler.clone(),
                payload,
            });
        }
    });
}

/// GLib idle callback executing a deferred local-file re-pin after navigation cancellation.
pub(super) extern "C" fn run_deferred_file_load(user_data: OpaquePtr) -> c_int {
    guarded((), || {
        // SAFETY: `user_data` is a `Box<Weak<Shared>>` passed to `g_idle_add_full`.
        if let Some(shared) = unsafe { upgrade_alive(user_data) } {
            shared.deferred_idle_id.set(None);
            shared.run_deferred_file_load();
        }
    });
    0
}

extern "C" fn on_button_press(_: OpaquePtr, event: OpaquePtr, data: OpaquePtr) -> c_int {
    guarded((), || {
        // SAFETY: The signal owns a Weak<Shared> and lends its GdkEventButton for this call.
        let Some(shared) = (unsafe { upgrade_alive(data) }) else {
            return;
        };
        if shared.visible.get()
            && let Some(host) = shared.x11.borrow().as_ref()
        {
            // SAFETY: The event belongs to this button-press signal on the GTK thread.
            let time = unsafe { (shared.api.gdk_event_get_time)(event) };
            host.focus_on_click(shared.api, time);
        }
    });
    0 // Let WebKit handle the click, including selection and field focus.
}

/// Attaches `GtkWindow`, `WebKitWebView`, `WebKitWebContext`, and `hermesExternal` signal handlers.
/// Returns `true` when the `script-message-received::hermesExternal` signal connected.
///
/// # Safety
/// `host_window`, `webview`, `ucm`, and `context` must be live `GObject`s on the GTK main thread.
// SAFETY: Caller passes live `GtkWindow`, `WebKitWebView`, `WebKitUserContentManager`, and `WebKitWebContext`.
pub(super) unsafe fn attach_core_handlers(
    shared: &Rc<Shared>,
    host_window: OpaquePtr,
    webview: OpaquePtr,
    ucm: OpaquePtr,
    context: OpaquePtr,
) -> bool {
    let api = shared.api;
    let record = |instance: OpaquePtr, signal: &str, cb: OpaquePtr| -> bool {
        // SAFETY: `instance` is live and `cb` matches `signal`'s C signature with `Weak<Shared>`.
        let id = unsafe { connect_signal(api, instance, signal, cb, Rc::downgrade(shared)) };
        if let Some(id) = id {
            shared.signals.borrow_mut().push((instance, id));
            true
        } else {
            false
        }
    };
    let _ = record(
        host_window,
        "destroy",
        on_host_destroy as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "destroy",
        on_webview_destroy as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "decide-policy",
        on_decide_policy as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "button-press-event",
        on_button_press as *const () as OpaquePtr,
    );
    let _ = record(webview, "create", on_create as *const () as OpaquePtr);
    let _ = record(
        webview,
        "permission-request",
        on_permission_request as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "script-dialog",
        on_script_dialog as *const () as OpaquePtr,
    );
    let _ = record(webview, "print", on_print as *const () as OpaquePtr);
    let _ = record(
        webview,
        "load-changed",
        on_load_changed as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "load-failed",
        on_load_failed as *const () as OpaquePtr,
    );
    let _ = record(
        webview,
        "web-process-terminated",
        on_web_process_terminated as *const () as OpaquePtr,
    );
    for sig in [
        "notify::uri",
        "notify::title",
        "notify::is-loading",
        "notify::estimated-load-progress",
    ] {
        let _ = record(webview, sig, on_notify_nav as *const () as OpaquePtr);
    }
    let download_cb = if shared.is_inline_preview {
        on_inline_download_started as *const () as OpaquePtr
    } else {
        on_download_started as *const () as OpaquePtr
    };
    let _ = record(context, "download-started", download_cb);
    if shared.is_inline_preview {
        return false;
    }
    record(
        ucm,
        &format!("script-message-received::{EXTERNAL_HANDLER}"),
        on_external_message as *const () as OpaquePtr,
    )
}
