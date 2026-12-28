//! Objective-C delegate callbacks and `ClassBuilder` registration for `WKWebView`.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::OnceLock;

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};

use super::ffi::*;
use super::inline_preview::{
    dispatch_bridge_message, is_pinned_portal_main_frame, read_external_handoff,
};
use super::nav_action::decide_action;
use super::panels::{js_alert, js_confirm, js_prompt, run_open_panel};
use super::scheme::{start_scheme_task, stop_scheme_task};
use crate::events::{BrowserEvent, NavState};
use crate::policy;

extern "C" fn decide_response(
    this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    navigation_response: *mut AnyObject,
    handler: &Block<dyn Fn(isize)>,
) {
    // SAFETY: `navigation_response` is a valid `WKNavigationResponse` provided by WebKit on the main thread.
    decide_guarded(handler, NAV_CANCEL, |answer| unsafe {
        let is_inline = shared(this).is_some_and(|s| s.is_inline_preview);
        let can_show: Bool = msg_send![navigation_response, canShowMIMEType];
        let response: *mut AnyObject = msg_send![navigation_response, response];
        let mut attachment = false;
        if !response.is_null() {
            let is_http: Bool = msg_send![response, isKindOfClass: class!(NSHTTPURLResponse)];
            if is_http.as_bool() {
                let v: *mut AnyObject = msg_send![response, valueForHTTPHeaderField: &*ns_string("Content-Disposition")];
                attachment = rust_string(v)
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("attachment");
            }
        }
        // Fail closed on nil response; otherwise Hermes Desktop downloads what it
        // cannot render and every attachment (L6). Inline previews cancel downloads.
        match policy::decide_response_action(!response.is_null(), can_show.as_bool(), attachment) {
            policy::ResponseDecision::Cancel => answer(NAV_CANCEL),
            policy::ResponseDecision::Download if is_inline => answer(NAV_CANCEL),
            policy::ResponseDecision::Download => answer(NAV_DOWNLOAD),
            policy::ResponseDecision::Allow => answer(NAV_ALLOW),
        }
    });
}

extern "C" fn did_start_provisional(
    this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    nav: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        let matched = s.host_nav.borrow_mut().did_start_provisional(nav as usize);
        s.sync_retained_navs();
        if trace_enabled() {
            // SAFETY: Web view pointer is a live `WKWebView` accessed on the main thread.
            let url = unsafe {
                let u: *mut AnyObject = msg_send![web_view, URL];
                url_string(u)
            };
            let hn = s.host_nav.borrow();
            trace_msg(format!(
                "did_start_provisional nav={nav:p} match={matched} host_nav={} pend={} url={}",
                hn.host_nav_in_flight,
                trace_opt_url(hn.approval.pending()),
                trace_url(&url)
            ));
        }
    });
}

extern "C" fn did_server_redirect(
    this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    nav: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        // SAFETY: Web view pointer is a live `WKWebView` accessed on the main thread.
        let url = unsafe {
            let u: *mut AnyObject = msg_send![web_view, URL];
            url_string(u)
        };
        // SAFETY: `nav` is null or a live `WKNavigation` pointer provided by WebKit on the main thread.
        let retained_nav: Option<Retained<AnyObject>> = unsafe { Retained::retain(nav) };
        let nav_ptr = retained_nav
            .as_ref()
            .map(|r| Retained::as_ptr(r) as usize)
            .unwrap_or(0);
        policy::handle_server_redirect(&mut s.host_nav.borrow_mut(), nav_ptr, &url, || {
            s.bump_host_generation()
        });
        if let Some(r) = retained_nav {
            let mut tv = s.retained_tainted_navs.borrow_mut();
            if !tv.iter().any(|(p, _)| *p == nav_ptr) {
                tv.push((nav_ptr, r));
            }
        }
        s.sync_retained_navs();
        if trace_enabled() {
            let hn = s.host_nav.borrow();
            trace_msg(format!(
                "server_redirect nav={nav:p} tainted_cnt={} active_non_local={} url={}",
                hn.tainted_nav_ptrs.len(),
                hn.active_chain_non_local,
                trace_url(&url)
            ));
        }
    });
}

extern "C" fn did_commit(this: &AnyObject, _: Sel, web_view: *mut AnyObject, nav: *mut AnyObject) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        // The pin moves only on a cross-document commit (Hermes Desktop (`preview-file-scope.ts:121-139`)).
        // SAFETY: `web_view` is null or a live `WKWebView` accessed on the main thread.
        let url = unsafe { web_view_url(web_view) };
        if trace_enabled() {
            let hn = s.host_nav.borrow();
            trace_msg(format!(
                "did_commit nav={nav:p} pend_before={} host_nav={} loads={} url={}",
                trace_opt_url(hn.approval.pending()),
                hn.host_nav_in_flight,
                hn.host_loads.len(),
                trace_url(&url)
            ));
        }
        // Never retain a spent `_hcap` capability token in `committed_url` (B3).
        let stored = policy::strip_capability_param(&url);
        s.bump_host_generation();
        s.gate
            .borrow_mut()
            .did_navigate(&stored, &s.host.file_scope);
        // Clear host-load state while dropping only `nav` from tainted pointers;
        // clears termination lock only for a verified host local commit (B1).
        s.host_nav.borrow_mut().did_commit_for(nav as usize, stored);
        s.sync_retained_navs();
        if !web_view.is_null() {
            // SAFETY: `web_view` is checked non-null and is a live `WKWebView` observed on the main thread during this delegate callback.
            *s.nav.borrow_mut() = unsafe { read_nav_state(&s, web_view) };
        }
        s.emit(BrowserEvent::NavStateChanged);
    });
}

// SAFETY: Caller must pass null or a live `WKWebView` pointer on the main thread.
unsafe fn web_view_url(web_view: *mut AnyObject) -> String {
    if web_view.is_null() {
        return String::new();
    }
    // SAFETY: `web_view` is checked non-null and live; `-[WKWebView URL]` returns null or an `NSURL`.
    unsafe { url_string(msg_send![web_view, URL]) }
}

/// The chrome's state; a `hermes-preview:` page reports its `file:///` URL.
///
/// # Safety
/// `web_view` is a live `WKWebView`.
// SAFETY: Caller must invoke on the main thread with a valid, live `WKWebView` pointer.
pub(super) unsafe fn read_nav_state(s: &Shared, web_view: *mut AnyObject) -> NavState {
    // SAFETY: Web view pointer is a live `WKWebView` accessed on the main thread.
    unsafe {
        let url: *mut AnyObject = msg_send![web_view, URL];
        let title: *mut AnyObject = msg_send![web_view, title];
        let back: Bool = msg_send![web_view, canGoBack];
        let forward: Bool = msg_send![web_view, canGoForward];
        let loading: Bool = msg_send![web_view, isLoading];
        let progress: f64 = msg_send![web_view, estimatedProgress];
        let progress = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        NavState {
            url: s.gate.borrow().display_url(&url_string(url)),
            title: rust_string(title),
            can_go_back: back.as_bool(),
            can_go_forward: forward.as_bool(),
            loading: loading.as_bool(),
            progress,
        }
    }
}

/// KVO: one of [`OBSERVED_KEYS`] changed on the web view.
extern "C" fn observe_value(
    this: &AnyObject,
    _: Sel,
    _key_path: *mut AnyObject,
    object: *mut AnyObject,
    _change: *mut AnyObject,
    _context: *mut c_void,
) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        if object.is_null() {
            return;
        }
        // SAFETY: View pointer is a live `WKWebView` observed on the main thread during this delegate callback.
        let next = unsafe { read_nav_state(&s, object) };
        let changed = {
            let mut nav = s.nav.borrow_mut();
            let changed = *nav != next;
            *nav = next;
            changed
        };
        if changed {
            s.emit(BrowserEvent::NavStateChanged);
        }
    });
}

/// `didFailProvisionalNavigation` / `didFailNavigation`: a navigation that was
/// cancelled or failed (before or after its request started) takes its
/// approval with it.
extern "C" fn did_fail(
    this: &AnyObject,
    sel: Sel,
    web_view: *mut AnyObject,
    nav: *mut AnyObject,
    error: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        if let Some(s) = unsafe { shared(this) } {
            if trace_enabled() {
                let code: isize = if error.is_null() {
                    0
                } else {
                    // SAFETY: `error` is checked non-null (or handled safely when null) and points to a valid `NSError` from WebKit.
                    unsafe { msg_send![error, code] }
                };
                let dom = if error.is_null() {
                    String::new()
                } else {
                    // SAFETY: Invokes documented Objective-C/WebKit FFI selectors with live pointers on the main thread.
                    unsafe {
                        let d: *mut AnyObject = msg_send![error, domain];
                        rust_string(d)
                    }
                };
                // SAFETY: `web_view` is null or a live `WKWebView` accessed on the main thread.
                let url = unsafe { web_view_url(web_view) };
                let hn = s.host_nav.borrow();
                trace_msg(format!(
                    "did_fail sel={:?} nav={nav:p} err={dom}:{code} pend_before={} host_nav={} loads={} url={}",
                    sel,
                    trace_opt_url(hn.approval.pending()),
                    hn.host_nav_in_flight,
                    hn.host_loads.len(),
                    trace_url(&url)
                ));
            }
            s.host_nav.borrow_mut().did_fail(nav as usize);
            s.sync_retained_navs();
            if !web_view.is_null() {
                // SAFETY: View pointer is a live `WKWebView` observed on the main thread during this delegate callback.
                *s.nav.borrow_mut() = unsafe { read_nav_state(&s, web_view) };
            }
            s.emit(BrowserEvent::NavStateChanged);
        }
    });
}

extern "C" fn did_finish(this: &AnyObject, _: Sel, web_view: *mut AnyObject, nav: *mut AnyObject) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        if let Some(s) = unsafe { shared(this) } {
            if trace_enabled() {
                // SAFETY: `web_view` is null or a live `WKWebView` accessed on the main thread.
                let url = unsafe { web_view_url(web_view) };
                let hn = s.host_nav.borrow();
                trace_msg(format!(
                    "did_finish nav={nav:p} host_nav={} loads={} url={}",
                    hn.host_nav_in_flight,
                    hn.host_loads.len(),
                    trace_url(&url)
                ));
            }
            s.host_nav
                .borrow_mut()
                .did_finish(nav as usize, std::time::Instant::now());
            s.sync_retained_navs();
            if !web_view.is_null() {
                // SAFETY: View pointer is a live `WKWebView` observed on the main thread during this delegate callback.
                *s.nav.borrow_mut() = unsafe { read_nav_state(&s, web_view) };
            }
            s.emit(BrowserEvent::NavStateChanged);
        }
    });
}

/// `webViewWebContentProcessDidTerminate:`: clears all in-flight navigation
/// state, `host_loads`, and approvals so a WebContent crash never leaves state
/// wedged. Desktop discards active preview guest leases on
/// `render-process-gone` (Hermes Desktop (`preview-guest-throttle.ts:195`)); it has no
/// pin-reset handler for a crashed preview renderer.
extern "C" fn web_content_terminated(this: &AnyObject, _: Sel, _web_view: *mut AnyObject) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        if let Some(s) = unsafe { shared(this) } {
            if trace_enabled() {
                let hn = s.host_nav.borrow();
                trace_msg(format!(
                    "web_content_terminated host_nav={} loads={} pend={}",
                    hn.host_nav_in_flight,
                    hn.host_loads.len(),
                    trace_opt_url(hn.approval.pending()),
                ));
            }
            s.bump_host_generation();
            s.gate.borrow_mut().clear_pin();
            s.host_nav.borrow_mut().web_content_terminated();
            s.sync_retained_navs();
            s.emit(BrowserEvent::NavStateChanged);
        }
    });
}

extern "C" fn did_become_download(
    this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    _src: *mut AnyObject,
    download: *mut AnyObject,
) {
    // SAFETY: `download` is a live `WKDownload` from WebKit and `this` is the registered `WingsBrowserDelegate`.
    guarded(|| unsafe {
        let _: () = msg_send![download, setDelegate: this];
    });
}

extern "C" fn decide_destination(
    this: &AnyObject,
    _: Sel,
    download: *mut AnyObject,
    response: *mut AnyObject,
    suggested: *mut AnyObject,
    completion: &Block<dyn Fn(*mut AnyObject)>,
) {
    let answered = std::cell::Cell::new(false);
    let answer = |dest: *mut AnyObject| {
        if !answered.replace(true) {
            completion.call((dest,));
        }
    };
    guarded(|| decide_destination_body(this, download, response, suggested, &answer));
    if !answered.get() {
        completion.call((ptr::null_mut(),));
    }
}

fn decide_destination_body(
    this: &AnyObject,
    download: *mut AnyObject,
    response: *mut AnyObject,
    suggested: *mut AnyObject,
    completion: &dyn Fn(*mut AnyObject),
) {
    // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
    let Some(s) = (unsafe { shared(this) }) else {
        completion(ptr::null_mut());
        return;
    };
    if s.is_inline_preview {
        completion(ptr::null_mut());
        return;
    }
    // SAFETY: Objective-C argument pointer is provided live by WebKit for the duration of this main-thread delegate callback.
    let (suggested, mime) = unsafe {
        let m: *mut AnyObject = msg_send![response, MIMEType];
        (rust_string(suggested), rust_string(m))
    };
    s.emit(BrowserEvent::DownloadStarted {
        suggested: suggested.clone(),
    });
    let plan = policy::download_plan(&suggested, &mime, &s.host.downloads_dir);
    let choose = &s.host.choose_download_path;
    let chosen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| choose(&plan)))
        .ok()
        .flatten();
    match chosen {
        Some(path) => {
            // `BrowserHost::choose_download_path` contract: a returned path is
            // replaced; the save dialog already confirmed that with the user.
            let _ = std::fs::remove_file(&path);
            s.downloads
                .borrow_mut()
                .push((download as usize, path.clone()));
            let url = file_url(&path);
            completion(Retained::as_ptr(&url) as *mut AnyObject);
        }
        None => {
            completion(ptr::null_mut());
            s.emit(BrowserEvent::DownloadFailed {
                reason: "cancelled".into(),
            });
        }
    }
}

extern "C" fn download_finished(this: &AnyObject, _: Sel, download: *mut AnyObject) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        let path = {
            let mut d = s.downloads.borrow_mut();
            d.iter()
                .position(|(k, _)| *k == download as usize)
                .map(|i| d.remove(i).1)
        };
        if let Some(path) = path {
            s.emit(BrowserEvent::DownloadFinished { path });
        }
    });
}

extern "C" fn download_failed(
    this: &AnyObject,
    _: Sel,
    download: *mut AnyObject,
    error: *mut AnyObject,
    _resume: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let Some(s) = (unsafe { shared(this) }) else {
            return;
        };
        s.downloads
            .borrow_mut()
            .retain(|(k, _)| *k != download as usize);
        let reason = if error.is_null() {
            String::new()
        } else {
            // SAFETY: `error` is checked non-null and points to a valid `NSError` from WebKit on the main thread.
            unsafe {
                let d: *mut AnyObject = msg_send![error, localizedDescription];
                rust_string(d)
            }
        };
        s.emit(BrowserEvent::DownloadFailed { reason });
    });
}

/// Every popup is denied and opens nothing (Hermes Desktop (`window-open-policy.ts:46-58`)).
extern "C" fn create_web_view(
    this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    _config: *mut AnyObject,
    action: *mut AnyObject,
    _features: *mut AnyObject,
) -> *mut AnyObject {
    // Whatever happens below (a panic included), no window opens.
    guarded(|| {
        // SAFETY: Objective-C argument pointer is provided live by WebKit for the duration of this main-thread delegate callback.
        let url = unsafe {
            let request: *mut AnyObject = msg_send![action, request];
            let u: *mut AnyObject = msg_send![request, URL];
            url_string(u)
        };
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let s = unsafe { shared(this) };
        let log = |origin: &str| {
            if let Some(s) = &s {
                s.emit(BrowserEvent::PopupDenied {
                    origin: origin.to_string(),
                });
            }
        };
        match policy::window_open_decision(&url, Some(&log)) {
            policy::WindowOpenDecision::Deny => {}
        }
    });
    ptr::null_mut()
}

/// WebKit `WKMediaCaptureType`: 0 = Camera, 1 = Microphone, 2 = CameraAndMicrophone.
/// Only Microphone (1) is allowed, and only for our own pinned Portal main frame;
/// Camera and CameraAndMicrophone are always denied because `bundle.sh` declares
/// only `NSMicrophoneUsageDescription` (not `NSCameraUsageDescription`).
const WK_MEDIA_CAPTURE_CAMERA: isize = 0;
const WK_MEDIA_CAPTURE_MICROPHONE: isize = 1;
const WK_MEDIA_CAPTURE_CAMERA_AND_MICROPHONE: isize = 2;

extern "C" fn media_permission(
    this: &AnyObject,
    _: Sel,
    _web_view: *mut AnyObject,
    _origin: *mut AnyObject,
    frame: *mut AnyObject,
    kind: isize,
    handler: &Block<dyn Fn(isize)>,
) {
    decide_guarded(handler, PERMISSION_DENY, |answer| {
        // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
        let s = unsafe { shared(this) };
        let name = match kind {
            WK_MEDIA_CAPTURE_MICROPHONE => "audioCapture",
            WK_MEDIA_CAPTURE_CAMERA | WK_MEDIA_CAPTURE_CAMERA_AND_MICROPHONE => "videoCapture",
            _ => "unknown",
        };
        let allowed = s.as_ref().is_some_and(|st| {
            let origin_ok = if kind == WK_MEDIA_CAPTURE_MICROPHONE {
                // SAFETY: `frame` is a live (or null) `WKFrameInfo` from WebKit on the main thread.
                unsafe { is_pinned_portal_main_frame(st, frame) }
            } else {
                false
            };
            policy::is_permission_allowed_for_view(
                st.is_portal,
                st.is_inline_preview,
                origin_ok,
                name,
            )
        });
        answer(if allowed {
            PERMISSION_GRANT
        } else {
            PERMISSION_DENY
        });
        if let Some(s) = s {
            s.emit(BrowserEvent::Permission {
                permission: name.into(),
                allowed,
            });
        }
    });
}

/// The isolated-world handoff script's message: admit and open externally.
extern "C" fn script_message(
    this: &AnyObject,
    _: Sel,
    ucc: *mut AnyObject,
    message: *mut AnyObject,
) {
    guarded(|| script_message_body(this, ucc, message));
}

fn script_message_body(this: &AnyObject, _ucc: *mut AnyObject, message: *mut AnyObject) {
    if message.is_null() {
        return;
    }
    // SAFETY: `this` is a `WingsBrowserDelegate` instance invoked by WebKit/KVO on the main thread.
    let Some(s) = (unsafe { shared(this) }) else {
        return;
    };
    // SAFETY: `message` is checked non-null and is a live `WKScriptMessage` for this main-thread callback.
    let (name, body) = unsafe {
        let name_obj: *mut AnyObject = msg_send![message, name];
        let body: *mut AnyObject = msg_send![message, body];
        (rust_string(name_obj), body)
    };
    if body.is_null() {
        return;
    }
    if name == EXTERNAL_HANDLER {
        if s.is_inline_preview {
            return;
        }
        // SAFETY: `body` is checked non-null and originates from the live `WKScriptMessage` in this callback.
        let Some((href, trusted, button)) = (unsafe { read_external_handoff(body) }) else {
            return;
        };
        let click = policy::GuestClick {
            button: Some(button as i64),
            is_trusted: Some(trusted),
            target: policy::GuestTarget::Element {
                blank_anchor_href: Some(&href),
            },
        };
        if let Some(url) = policy::blank_link_external_target(&click) {
            s.open_external(&url);
            s.emit(BrowserEvent::OpenedExternally { url });
        }
        return;
    }
    if s.bridge_handlers.iter().any(|handler| handler == &name) {
        // SAFETY: `message` and `body` are checked non-null and remain live for this main-thread callback.
        unsafe { dispatch_bridge_message(&s, message, body, name) };
    }
}

/// Clears `STATE_IVAR` to null and drops any owned `Box<Rc<Shared>>`.
///
/// # Safety
/// `delegate` must be a live `WingsBrowserDelegate` whose `STATE_IVAR` holds
/// either null or an owned `Box<Rc<Shared>>`, with no concurrent teardown.
// SAFETY: Caller passes a live `WingsBrowserDelegate` during single-owner teardown of `STATE_IVAR`.
pub(super) unsafe fn take_delegate_state(delegate: &AnyObject) {
    if let Some(ivar) = delegate_class().instance_variable(STATE_IVAR) {
        // SAFETY: `STATE_IVAR` is registered on `WingsBrowserDelegate` as `*mut c_void`.
        unsafe {
            let slot = ivar.load_ptr::<*mut c_void>(delegate);
            let raw = ptr::replace(slot, ptr::null_mut());
            if !raw.is_null() {
                drop(Box::from_raw(raw.cast::<Rc<Shared>>()));
            }
        }
    }
}

/// Frees any `STATE_IVAR` still owned when `WkWebView::drop` did not run
/// (e.g., unwind during construction or `mem::forget`), then calls `[super dealloc]`.
extern "C" fn delegate_dealloc(this: NonNull<AnyObject>, _cmd: Sel) {
    guarded(|| {
        // SAFETY: `this` is a `WingsBrowserDelegate` being deallocated; the temporary
        // reference ends before `[super dealloc]` frees the instance.
        unsafe { take_delegate_state(this.as_ref()) };
    });
    // SAFETY: `WingsBrowserDelegate` directly subclasses `NSObject`, no reference to
    // `this` remains live, and the Objective-C runtime calls `dealloc` at most once.
    unsafe {
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

pub(super) fn delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut b = ClassBuilder::new(c"WingsBrowserDelegate", class!(NSObject)).expect("registered once");
        b.add_ivar::<*mut c_void>(STATE_IVAR);
        // SAFETY: Registers `extern "C"` method implementations matching the corresponding Objective-C selector signatures.
        unsafe {
            b.add_method(sel!(dealloc), delegate_dealloc as extern "C" fn(_, _));
            b.add_method(
                sel!(webView:decidePolicyForNavigationAction:decisionHandler:),
                decide_action as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(webView:decidePolicyForNavigationResponse:decisionHandler:),
                decide_response as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(sel!(webView:didStartProvisionalNavigation:), did_start_provisional as extern "C" fn(_, _, _, _));
            b.add_method(
                sel!(webView:didReceiveServerRedirectForProvisionalNavigation:),
                did_server_redirect as extern "C" fn(_, _, _, _),
            );
            b.add_method(sel!(webView:didCommitNavigation:), did_commit as extern "C" fn(_, _, _, _));
            b.add_method(sel!(webView:didFinishNavigation:), did_finish as extern "C" fn(_, _, _, _));
            b.add_method(sel!(webView:didFailProvisionalNavigation:withError:), did_fail as extern "C" fn(_, _, _, _, _));
            b.add_method(sel!(webView:didFailNavigation:withError:), did_fail as extern "C" fn(_, _, _, _, _));
            b.add_method(sel!(webViewWebContentProcessDidTerminate:), web_content_terminated as extern "C" fn(_, _, _));
            b.add_method(
                sel!(webView:navigationAction:didBecomeDownload:),
                did_become_download as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(webView:navigationResponse:didBecomeDownload:),
                did_become_download as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:),
                decide_destination as extern "C" fn(_, _, _, _, _, _),
            );
            b.add_method(sel!(downloadDidFinish:), download_finished as extern "C" fn(_, _, _));
            b.add_method(
                sel!(download:didFailWithError:resumeData:),
                download_failed as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
                create_web_view as extern "C" fn(_, _, _, _, _, _) -> _,
            );
            b.add_method(
                sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
                media_permission as extern "C" fn(_, _, _, _, _, _, _),
            );
            b.add_method(
                sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
                js_alert as extern "C" fn(_, _, _, _, _, _),
            );
            b.add_method(
                sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
                js_confirm as extern "C" fn(_, _, _, _, _, _),
            );
            b.add_method(
                sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:),
                js_prompt as extern "C" fn(_, _, _, _, _, _, _),
            );
            b.add_method(
                sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
                run_open_panel as extern "C" fn(_, _, _, _, _, _),
            );
            b.add_method(
                sel!(userContentController:didReceiveScriptMessage:),
                script_message as extern "C" fn(_, _, _, _),
            );
            b.add_method(
                sel!(observeValueForKeyPath:ofObject:change:context:),
                observe_value as extern "C" fn(_, _, _, _, _, _),
            );
            b.add_method(sel!(webView:startURLSchemeTask:), start_scheme_task as extern "C" fn(_, _, _, _));
            b.add_method(sel!(webView:stopURLSchemeTask:), stop_scheme_task as extern "C" fn(_, _, _, _));
        }
        for proto in [c"WKNavigationDelegate", c"WKUIDelegate", c"WKScriptMessageHandler", c"WKDownloadDelegate", c"WKURLSchemeHandler"] {
            if let Some(p) = objc2::runtime::AnyProtocol::get(proto) {
                b.add_protocol(p);
            }
        }
        b.register()
    })
}
