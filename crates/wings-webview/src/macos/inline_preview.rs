//! Inline preview and extracted bridge/appearance helpers for the macOS `WKWebView` backend.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};

use super::ffi::{
    EXTERNAL_HANDLER, MAX_BRIDGE_PAYLOAD_BYTES, NS_UTF8_STRING_ENCODING, Shared,
    USER_SCRIPT_AT_DOCUMENT_START, debug_assert_main_thread, frame_matches_portal_origin,
    is_portal_bridge_handler, ns_string, responds, rust_opt_string, rust_string, url_opt_string,
};
use crate::backend::BrowserHost;
use crate::events::{
    BrowserEvent, CornerMask, MAX_INLINE_BRIDGE_BYTES, NavState, is_inline_preview_handler,
    is_inline_preview_security_origin, is_inline_preview_source_url,
};
use crate::policy::{self, FileGate};

/// Inner corner radius matching `PORTAL_RADIUS_FRAME` (15.0 pt) minus the
/// 1 px border so the embedded Portal `WKWebView` sits flush inside its card.
const PORTAL_CORNER_RADIUS: f64 = 14.0;

pub(super) fn filter_bridge_handlers(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw {
        let name = entry.trim();
        if !name.is_empty()
            && !name.contains('\0')
            && name != EXTERNAL_HANDLER
            && !out.iter().any(|existing| existing == name)
        {
            out.push(name.to_string());
        }
    }
    out
}

pub(super) fn new_shared(
    host: BrowserHost,
    bridge_handlers: Vec<String>,
    is_portal: bool,
    allow_local_file_scheme: bool,
    is_inline_preview: bool,
) -> Rc<Shared> {
    Rc::new(Shared {
        host,
        gate: RefCell::new(FileGate::default()),
        nav: RefCell::new(NavState::default()),
        downloads: RefCell::new(Vec::<(usize, PathBuf)>::new()),
        host_nav: RefCell::new(policy::HostNavTracker::default()),
        retained_host_nav: RefCell::new(None),
        retained_approval_nav: RefCell::new(None),
        retained_tainted_navs: RefCell::new(Vec::new()),
        host_generation: Cell::new(0),
        bridge_handlers,
        is_portal,
        allow_local_file_scheme,
        is_inline_preview,
        portal_origin: RefCell::new(None),
        corner_clip: Cell::new(None),
    })
}

/// # Safety
/// `view` must be a live `NSView` on the main AppKit thread.
// SAFETY: Caller passes a live `NSView` on the main AppKit thread.
pub(super) unsafe fn apply_corner_clip(view: &AnyObject, radius_pt: f32, mask: CornerMask) -> bool {
    let radius = if mask.is_empty() || !radius_pt.is_finite() || radius_pt <= 0.0 {
        0.0f64
    } else {
        f64::from(radius_pt)
    };
    // SAFETY: `view` is a live layer-backed `NSView` configured with checked selectors on the main thread.
    unsafe {
        let _: () = msg_send![view, setWantsLayer: Bool::YES];
        let layer: *mut AnyObject = msg_send![view, layer];
        if layer.is_null() {
            return false;
        }
        if responds(layer, sel!(setMaskedCorners:)) {
            let flipped = responds(layer, sel!(isGeometryFlipped)) && {
                let is_flipped: Bool = msg_send![layer, isGeometryFlipped];
                is_flipped.as_bool()
            };
            let bits = if radius > 0.0 {
                mask.to_ca_corner_mask(flipped)
            } else {
                CornerMask::ALL.to_ca_corner_mask(flipped)
            };
            let _: () = msg_send![layer, setMaskedCorners: bits];
        }
        if responds(layer, sel!(setCornerRadius:)) && responds(layer, sel!(setMasksToBounds:)) {
            let _: () = msg_send![layer, setCornerRadius: radius];
            let _: () = msg_send![layer, setMasksToBounds: Bool::new(radius > 0.0)];
        }
    }
    true
}

/// # Safety
/// `view` must be a live `NSView` on the main AppKit thread.
// SAFETY: Caller passes a live `NSView` on the main AppKit thread.
pub(super) unsafe fn sync_corner_clip(
    view: &AnyObject,
    cache: &Cell<Option<(u32, CornerMask)>>,
    radius_pt: f32,
    mask: CornerMask,
) {
    debug_assert_main_thread("sync_corner_clip");
    let norm_r = if mask.is_empty() || !radius_pt.is_finite() || radius_pt <= 0.0 {
        0.0
    } else {
        radius_pt
    };
    let norm_mask = if norm_r > 0.0 { mask } else { CornerMask::NONE };
    let next = (norm_r.to_bits(), norm_mask);
    if cache.get() != Some(next) {
        // SAFETY: Forwarded from the caller's live main-thread `NSView` guarantee.
        if unsafe { apply_corner_clip(view, norm_r, norm_mask) } {
            // Only cache once attached to a window so `layer.isGeometryFlipped` is finalized.
            // SAFETY: `view` is a live `NSView` queried on the main thread.
            let win: *mut AnyObject = unsafe { msg_send![view, window] };
            if !win.is_null() {
                cache.set(Some(next));
            }
        }
    }
}

/// Installs document-start permission and print guards on `ucc`.
/// For Portal views, the main frame receives the Portal permission list (leaving camera/mic to
/// OS TCC) and native `window.print()`, while subframes still receive the strict preview deny
/// list and print guard. Non-portal views keep the strict preview scripts on every frame.
///
/// # Safety
/// `ucc` must be a live `WKUserContentController` on the main AppKit thread.
// SAFETY: Caller passes a live `WKUserContentController` on the main AppKit thread.
pub(super) unsafe fn add_policy_scripts(ucc: &AnyObject, is_portal: bool) {
    let portal_perm = is_portal.then(policy::portal_permission_deny_script);
    let preview_perm = policy::permission_deny_script();
    let print_script = if is_portal {
        policy::PORTAL_SUBFRAME_PRINT_GUARD_SCRIPT
    } else {
        policy::PRINT_GUARD_SCRIPT
    };
    let mut entries: Vec<(&str, Bool)> = Vec::with_capacity(3);
    if let Some(ref script) = portal_perm {
        entries.push((script.as_str(), Bool::YES));
    }
    entries.push((preview_perm.as_str(), Bool::NO));
    entries.push((print_script, Bool::NO));
    // SAFETY: `ucc` is a live `WKUserContentController` on the main thread; each script is owned.
    unsafe {
        for (source, main_only) in entries {
            let script: Allocated<AnyObject> = msg_send![class!(WKUserScript), alloc];
            let script: Retained<AnyObject> = msg_send![
                script,
                initWithSource: &*ns_string(source),
                injectionTime: USER_SCRIPT_AT_DOCUMENT_START,
                forMainFrameOnly: main_only
            ];
            let _: () = msg_send![ucc, addUserScript: &*script];
        }
    }
}

/// Returns `true` when `frame` is the main frame of a pinned non-inline-preview Portal view and
/// its security origin matches the exact pinned loopback origin.
///
/// # Safety
/// When non-null, `frame` must be a live `WKFrameInfo` on the main AppKit thread.
// SAFETY: Caller supplies a live (or null) `WKFrameInfo` from a WebKit delegate callback.
pub(super) unsafe fn is_pinned_portal_main_frame(s: &Shared, frame: *mut AnyObject) -> bool {
    if !s.is_portal || s.is_inline_preview || frame.is_null() {
        return false;
    }
    let Some(pinned) = s.portal_origin.borrow().clone() else {
        return false;
    };
    // SAFETY: `frame` is non-null and live per the caller contract.
    unsafe {
        let is_main: Bool = msg_send![frame, isMainFrame];
        is_main.as_bool() && frame_matches_portal_origin(frame, &pinned)
    }
}

/// # Safety
/// `view` must be a live `WKWebView` on the main AppKit thread.
// SAFETY: Caller passes a live `WKWebView` on the main AppKit thread.
pub(super) unsafe fn configure_transparent_appearance(view: &AnyObject, is_portal: bool) {
    // SAFETY: `view` is a live `WKWebView` configured with standard KVC/AppKit selectors on the main thread.
    unsafe {
        let no: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
        let _: () = msg_send![view, setValue: &*no, forKey: &*ns_string("drawsBackground")];
        if responds(view, sel!(setUnderPageBackgroundColor:)) {
            let clear: *mut AnyObject = msg_send![class!(NSColor), clearColor];
            let _: () = msg_send![view, setUnderPageBackgroundColor: clear];
        }
        if is_portal {
            let _ = apply_corner_clip(view, PORTAL_CORNER_RADIUS as f32, CornerMask::ALL);
        }
    }
}

/// Fullscreen is one of the two permissions Desktop grants, and an inline preview gets it only as
/// the media player, which also starts on its own because Play was pressed in the message.
///
/// # Safety
/// `config` and `prefs` must be a live `WKWebViewConfiguration` and its `WKPreferences`.
// SAFETY: Caller passes a live configuration and its preferences on the main AppKit thread.
pub(super) unsafe fn configure_playback(
    config: &AnyObject,
    prefs: &AnyObject,
    is_inline_preview: bool,
    media: bool,
) {
    // SAFETY: both objects are live per the caller contract, and each selector is checked first.
    unsafe {
        if (!is_inline_preview || media) && responds(prefs, sel!(setElementFullscreenEnabled:)) {
            let _: () = msg_send![prefs, setElementFullscreenEnabled: Bool::YES];
        }
        let autoplay = sel!(setMediaTypesRequiringUserActionForPlayback:);
        if media && responds(config, autoplay) {
            let _: () = msg_send![config, setMediaTypesRequiringUserActionForPlayback: 0usize];
        }
    }
}

/// # Safety
/// `frame_info` must be a non-null, live `WKFrameInfo` pointer on the main thread.
// SAFETY: Caller must pass a non-null, live `WKFrameInfo` pointer on the main thread.
unsafe fn frame_is_inline_preview_source(frame_info: *mut AnyObject) -> bool {
    // SAFETY: `frame_info` is a live `WKFrameInfo` per the caller contract.
    unsafe {
        let origin_obj: *mut AnyObject = msg_send![frame_info, securityOrigin];
        if origin_obj.is_null() {
            return false;
        }
        let proto_obj: *mut AnyObject = msg_send![origin_obj, protocol];
        let host_obj: *mut AnyObject = msg_send![origin_obj, host];
        let port: isize = msg_send![origin_obj, port];
        let proto = rust_opt_string(proto_obj).unwrap_or_default();
        let host = rust_opt_string(host_obj).unwrap_or_default();
        if !is_inline_preview_security_origin(&proto, &host, port) {
            return false;
        }
        let req: *mut AnyObject = msg_send![frame_info, request];
        if req.is_null() {
            return false;
        }
        let req_url_obj: *mut AnyObject = msg_send![req, URL];
        let Some(req_url) = url_opt_string(req_url_obj) else {
            return false;
        };
        is_inline_preview_source_url(&req_url)
    }
}

/// # Safety
/// `body` must be a non-null Objective-C object from `WKScriptMessage.body` on the main thread.
// SAFETY: Caller must pass a non-null Objective-C object from `WKScriptMessage.body` on the main thread.
pub(super) unsafe fn read_external_handoff(body: *mut AnyObject) -> Option<(String, bool, isize)> {
    // SAFETY: `body` is a live Objective-C object per the caller contract.
    unsafe {
        let is_dict: Bool = msg_send![body, isKindOfClass: class!(NSDictionary)];
        if !is_dict.as_bool() {
            return None;
        }
        let href: *mut AnyObject = msg_send![body, objectForKey: &*ns_string("href")];
        let trusted: *mut AnyObject = msg_send![body, objectForKey: &*ns_string("trusted")];
        let button: *mut AnyObject = msg_send![body, objectForKey: &*ns_string("button")];
        let is_str: Bool = if href.is_null() {
            Bool::NO
        } else {
            msg_send![href, isKindOfClass: class!(NSString)]
        };
        let trusted_is_num: Bool = if trusted.is_null() {
            Bool::NO
        } else {
            msg_send![trusted, isKindOfClass: class!(NSNumber)]
        };
        let trusted = trusted_is_num.as_bool() && {
            let b: Bool = msg_send![trusted, boolValue];
            b.as_bool()
        };
        let button_is_num: Bool = if button.is_null() {
            Bool::NO
        } else {
            msg_send![button, isKindOfClass: class!(NSNumber)]
        };
        let button: isize = if button_is_num.as_bool() {
            msg_send![button, integerValue]
        } else {
            // Preserve the fail-closed sentinel: `guest_external_handoff` treats `0` as primary click.
            -1
        };
        Some((
            if is_str.as_bool() {
                rust_string(href)
            } else {
                String::new()
            },
            trusted,
            button,
        ))
    }
}

/// # Safety
/// `message` and `body` must be non-null `WKScriptMessage` and body pointers live on the main thread.
// SAFETY: Caller must pass non-null `WKScriptMessage` and `body` pointers live on the main thread.
unsafe fn read_bridge_payload(
    message: *mut AnyObject,
    body: *mut AnyObject,
    required_portal_origin: Option<&str>,
    is_inline_handler: bool,
) -> Option<String> {
    let max_bytes = if is_inline_handler {
        MAX_INLINE_BRIDGE_BYTES
    } else {
        MAX_BRIDGE_PAYLOAD_BYTES
    };
    // SAFETY: `message` and `body` are live Objective-C objects per the caller contract.
    unsafe {
        let frame_info: *mut AnyObject = msg_send![message, frameInfo];
        if frame_info.is_null() {
            return None;
        }
        let is_main: Bool = msg_send![frame_info, isMainFrame];
        if !is_main.as_bool() {
            return None;
        }
        if let Some(pinned) = required_portal_origin
            && !frame_matches_portal_origin(frame_info, pinned)
        {
            return None;
        }
        if is_inline_handler && !frame_is_inline_preview_source(frame_info) {
            return None;
        }
        let is_str: Bool = msg_send![body, isKindOfClass: class!(NSString)];
        if !is_str.as_bool() {
            return None;
        }
        let utf16_len: usize = msg_send![body, length];
        if utf16_len > max_bytes || (is_inline_handler && utf16_len == 0) {
            return None;
        }
        let utf8_len: usize = msg_send![body, lengthOfBytesUsingEncoding: NS_UTF8_STRING_ENCODING];
        if utf8_len > max_bytes || (utf16_len > 0 && utf8_len == 0) {
            return None;
        }
        let payload = rust_opt_string(body)?;
        // Reject embedded U+0000 (`CStr::from_ptr` stops early so `payload.len() < utf8_len`).
        (payload.len() == utf8_len && payload.len() <= max_bytes).then_some(payload)
    }
}

/// Validates and emits a registered Portal, inline preview, or custom bridge message.
///
/// # Safety
/// `message` and `body` must be non-null `WKScriptMessage` and body pointers live on the main thread.
// SAFETY: Caller passes non-null `WKScriptMessage` and `body` pointers live on the main thread.
pub(super) unsafe fn dispatch_bridge_message(
    s: &Shared,
    message: *mut AnyObject,
    body: *mut AnyObject,
    name: String,
) {
    let is_inline_handler = is_inline_preview_handler(&name);
    if is_inline_handler && s.is_portal {
        return;
    }
    let required_origin = if s.is_portal || is_portal_bridge_handler(&name) {
        let Some(pinned) = s.portal_origin.borrow().clone() else {
            return;
        };
        Some(pinned)
    } else {
        None
    };
    // SAFETY: `message` and `body` are verified non-null and live per the caller contract.
    let payload = unsafe {
        read_bridge_payload(message, body, required_origin.as_deref(), is_inline_handler)
    };
    if let Some(payload) = payload {
        s.emit(BrowserEvent::BridgeMessage {
            handler: name,
            payload,
        });
    }
}
