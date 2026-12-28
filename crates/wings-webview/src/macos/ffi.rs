//! Objective-C / libdispatch FFI helpers, tracing, and shared delegate state.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use block2::Block;
use objc2::encode::{Encode, Encoding};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{class, msg_send, sel};

use crate::backend::BrowserHost;
use crate::events::{BrowserEvent, LoadRefused, NavState};
use crate::policy::{self, FileGate};

#[link(name = "WebKit", kind = "framework")]
// SAFETY: Links the system WebKit.framework on macOS; no symbols are declared or invoked here.
unsafe extern "C" {}

// libdispatch (part of libSystem): run a re-pinned file load on the next
// main-queue turn, after WebKit has finished cancelling the page's navigation.
// SAFETY: Declares standard macOS libdispatch ABI symbols (`_dispatch_main_q`, `dispatch_get_global_queue`, `dispatch_async_f`).
unsafe extern "C" {
    pub(super) static _dispatch_main_q: c_void;
    pub(super) fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    pub(super) fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const c_void;
}
pub(super) const QOS_CLASS_USER_INITIATED: isize = 0x19;
/// `NSURLErrorFileDoesNotExist`: what a refused local request fails with.
pub(super) const URL_ERROR_FILE_DOES_NOT_EXIST: isize = -1100;

/// Runs `f`, swallowing a panic so it cannot unwind into Objective-C.
pub(super) fn guarded(f: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
}

/// Runs a decision callback body that must answer `handler` exactly once:
/// `answer` ignores repeats, and a panic before any answer sends `fallback`.
pub(super) fn decide_guarded(
    handler: &Block<dyn Fn(isize)>,
    fallback: isize,
    f: impl FnOnce(&dyn Fn(isize)),
) {
    let answered = std::cell::Cell::new(false);
    let answer = |v: isize| {
        if !answered.replace(true) {
            handler.call((v,));
        }
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&answer)));
    if !answered.get() {
        handler.call((fallback,));
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgPoint {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgSize {
    pub width: f64,
    pub height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgRect {
    pub origin: CgPoint,
    pub size: CgSize,
}
// SAFETY: `CgPoint` is `#[repr(C)]` with two `f64` fields matching Objective-C `CGPoint` on 64-bit macOS.
unsafe impl Encode for CgPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}
// SAFETY: `CgSize` is `#[repr(C)]` with two `f64` fields matching Objective-C `CGSize` on 64-bit macOS.
unsafe impl Encode for CgSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}
// SAFETY: `CgRect` is `#[repr(C)]` containing `CgPoint` and `CgSize`, matching Objective-C `CGRect`.
unsafe impl Encode for CgRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CgPoint::ENCODING, CgSize::ENCODING]);
}

pub(super) const NAV_CANCEL: isize = 0;
pub(super) const NAV_ALLOW: isize = 1;
pub(super) const NAV_DOWNLOAD: isize = 2;
pub(super) const NAV_TYPE_LINK_ACTIVATED: isize = 0;
pub(super) const NAV_TYPE_RELOAD: isize = 3;
pub(super) const PERMISSION_DENY: isize = 2;
pub(super) const PERMISSION_GRANT: isize = 1;
pub(super) const USER_SCRIPT_AT_DOCUMENT_START: isize = 0;
pub(super) const EXTERNAL_HANDLER: &str = "hermesExternal";
pub(super) const MAX_BRIDGE_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
pub(super) const NS_UTF8_STRING_ENCODING: usize = 4;
pub(super) const RANGE_HEADER: &str = "Range";
pub(super) const HANDOFF_WORLD: &str = "hermes-preview-guest";
/// The `WKWebView` properties the chrome follows (NavState).
pub(super) const OBSERVED_KEYS: [&str; 6] = [
    "URL",
    "title",
    "loading",
    "canGoBack",
    "canGoForward",
    "estimatedProgress",
];
pub(super) const KVO_NEW: usize = 0x01;

/// Diagnostic trace (off unless `BROWSER_CHECK_TRACE` is set); redacts every
/// origin token to a stable per-thread label `T1` and replaces every path,
/// secret, query value, and fragment with a shape-only placeholder.
pub(super) fn trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BROWSER_CHECK_TRACE").is_some())
}

pub(super) fn trace_url(url: &str) -> String {
    thread_local! {
        static TOKENS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }
    policy::redact_trace_url_with(url, |auth| {
        TOKENS.with(|t| {
            let mut v = t.borrow_mut();
            let idx = match v.iter().position(|x| x == auth) {
                Some(i) => i + 1,
                None => {
                    v.push(auth.to_string());
                    v.len()
                }
            };
            format!("T{idx}")
        })
    })
}

pub(super) fn trace_opt_url(url: Option<&str>) -> String {
    url.map(trace_url).unwrap_or_else(|| "none".into())
}

pub(super) fn trace_msg(msg: impl std::fmt::Display) {
    if trace_enabled() {
        eprintln!("TRACE\t{msg}");
    }
}

/// Whether WebKit's `WKWebView` class is loaded, i.e. a backend can be created.
/// Looks the class up without creating anything.
pub fn webkit_present() -> bool {
    AnyClass::get(c"WKWebView").is_some()
}

/// Creates an `NSString` from UTF-8 `text`.
///
/// Any embedded NUL (`'\0'`) bytes are silently stripped before constructing
/// the `NSString` via `initWithBytes:length:encoding:`. Callers passing untrusted
/// or security-sensitive strings (such as URLs, HTML, scripts, filenames, or
/// HTTP headers) must validate, normalize, or reject embedded NULs beforehand
/// if silent removal would change their meaning.
pub(crate) fn ns_string(text: &str) -> Retained<AnyObject> {
    let clean: Cow<'_, str> = if text.as_bytes().contains(&0) {
        Cow::Owned(text.replace('\0', ""))
    } else {
        Cow::Borrowed(text)
    };
    let bytes = clean.as_bytes();
    // SAFETY: `bytes` is valid UTF-8 with no embedded NUL bytes and remains live while Foundation copies it.
    unsafe {
        if bytes.is_empty() {
            return msg_send![class!(NSString), string];
        }
        let alloc: Allocated<AnyObject> = msg_send![class!(NSString), alloc];
        let s: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithBytes: bytes.as_ptr().cast::<c_void>(),
            length: bytes.len(),
            encoding: NS_UTF8_STRING_ENCODING
        ];
        match s {
            Some(s) => s,
            None => msg_send![class!(NSString), string],
        }
    }
}

/// Asserts in debug builds that the caller is executing on the AppKit main thread.
pub(super) fn debug_assert_main_thread(op: &str) {
    #[cfg(debug_assertions)]
    {
        // SAFETY: `+[NSThread isMainThread]` is a thread-safe Foundation class getter.
        let is_main: Bool = unsafe { msg_send![class!(NSThread), isMainThread] };
        debug_assert!(is_main.as_bool(), "{op} must run on the main thread");
    }
    #[cfg(not(debug_assertions))]
    let _ = op;
}

/// # Safety
/// `s` is null or an `NSString`.
// SAFETY: Caller must pass either a null pointer or a valid `NSString` Objective-C object pointer.
pub(super) unsafe fn rust_opt_string(s: *mut AnyObject) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: `s` is checked non-null and guaranteed to be a valid `NSString` by the caller.
    let p: *const c_char = unsafe { msg_send![s, UTF8String] };
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is checked non-null and points to the NUL-terminated UTF-8 buffer returned by `NSString::UTF8String`.
    Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// # Safety
/// `s` is null or an `NSString`.
// SAFETY: Caller must pass either a null pointer or a valid `NSString` Objective-C object pointer.
pub(super) unsafe fn rust_string(s: *mut AnyObject) -> String {
    // SAFETY: Pointer originates from an `NSString`-returning Objective-C getter or caller contract (may be null).
    unsafe { rust_opt_string(s) }.unwrap_or_default()
}

pub(super) fn file_url(path: &Path) -> Retained<AnyObject> {
    // SAFETY: Invokes `NSURL::fileURLWithPath:` with a valid retained `NSString`.
    unsafe { msg_send![class!(NSURL), fileURLWithPath: &*ns_string(&path.to_string_lossy())] }
}

/// # Safety
/// `url` is null or an `NSURL`.
/// Returns `None` if `url` is null or `[url absoluteString]` is `nil` (or has
/// a null UTF-8 buffer) so callers that distinguish a missing URL from WebKit's
/// explicit empty `""` fail closed (B5).
// SAFETY: Caller must pass either a null pointer or a valid `NSURL` Objective-C object pointer.
pub(super) unsafe fn url_opt_string(url: *mut AnyObject) -> Option<String> {
    if url.is_null() {
        return None;
    }
    // SAFETY: `url` is checked non-null and guaranteed to be a valid `NSURL` by the caller.
    let s: *mut AnyObject = unsafe { msg_send![url, absoluteString] };
    // SAFETY: Pointer originates from an `NSString`-returning Objective-C getter or caller contract (may be null).
    unsafe { rust_opt_string(s) }
}

/// # Safety
/// `url` is null or an `NSURL`.
// SAFETY: Caller must pass either a null pointer or a valid `NSURL` Objective-C object pointer.
pub(super) unsafe fn url_string(url: *mut AnyObject) -> String {
    // SAFETY: Pointer is null or a valid `NSURL` per caller contract.
    unsafe { url_opt_string(url) }.unwrap_or_default()
}

pub(super) fn responds(obj: *const AnyObject, selector: Sel) -> bool {
    if obj.is_null() {
        return false;
    }
    // SAFETY: `obj` is checked non-null and points to a live Objective-C object.
    let r: Bool = unsafe { msg_send![obj, respondsToSelector: selector] };
    r.as_bool()
}

/// What the delegates share with the view.
pub(super) struct Shared {
    pub(super) host: BrowserHost,
    pub(super) gate: RefCell<FileGate>,
    pub(super) nav: RefCell<NavState>,
    /// Destinations of downloads in flight, keyed by `WKDownload` pointer.
    pub(super) downloads: RefCell<Vec<(usize, PathBuf)>>,
    /// Unified host-load, approval, committed-URL, and in-flight state
    /// (`policy::HostNavTracker`), shared with `RecordingWebView`.
    pub(super) host_nav: RefCell<policy::HostNavTracker>,
    /// Retained `WKNavigation` backing `host_nav.host_nav_ptr` so WebKit
    /// cannot free and recycle the address while it is used as identity.
    pub(super) retained_host_nav: RefCell<Option<(usize, Retained<AnyObject>)>>,
    /// Retained `WKNavigation` backing `host_nav.approval_nav_ptr`.
    pub(super) retained_approval_nav: RefCell<Option<(usize, Retained<AnyObject>)>>,
    /// Retained `WKNavigation` objects backing `host_nav.tainted_nav_ptrs`
    /// (server redirects that may never land on local files or preview URLs).
    pub(super) retained_tainted_navs: RefCell<Vec<(usize, Retained<AnyObject>)>>,
    /// Bumped by every host load, so a deferred re-pin never overrides a newer one.
    pub(super) host_generation: std::cell::Cell<u64>,
    /// Deduplicated page-world bridge script message handler names registered for this view.
    pub(super) bridge_handlers: Vec<String>,
    /// Whether this view uses [`crate::bridge::PORTAL_PARTITION`].
    pub(super) is_portal: bool,
    /// Whether the `hermes-preview:` local file scheme is registered and enabled.
    pub(super) allow_local_file_scheme: bool,
    /// Whether this view runs as a restricted ephemeral inline preview host.
    pub(super) is_inline_preview: bool,
    /// Exact pinned loopback `http://<host>:<port>` origin for the embedded Portal,
    /// set when the host calls `WebViewBackend::load_url` with a loopback URL.
    pub(super) portal_origin: RefCell<Option<String>>,
    /// Last applied `(radius_pt.to_bits(), CornerMask)` so unchanged frames skip ObjC calls.
    pub(super) corner_clip: std::cell::Cell<Option<(u32, crate::events::CornerMask)>>,
}

impl Shared {
    /// Synchronizes retained `WKNavigation` objects with `host_nav`'s tracked
    /// pointers. Drops a retained object as soon as its pointer is cleared
    /// (reset, commit, fail, finish, termination, supersede, revoke, consume,
    /// or drop), and never drops it on `expire_if_stale` while the pointer
    /// can still be compared.
    pub(super) fn sync_retained_navs(&self) {
        let (h_ptr, a_ptr, tainted) = {
            let hn = self.host_nav.borrow();
            (
                hn.host_nav_ptr,
                hn.approval_nav_ptr,
                hn.tainted_nav_ptrs.clone(),
            )
        };
        let host_obj = {
            let mut rh = self.retained_host_nav.borrow_mut();
            if h_ptr == 0 || rh.as_ref().is_some_and(|(p, _)| *p != h_ptr) {
                *rh = None;
            }
            rh.as_ref().map(|(p, r)| (*p, r.clone()))
        };
        {
            let mut ra = self.retained_approval_nav.borrow_mut();
            if a_ptr == 0 {
                *ra = None;
            } else if ra.as_ref().is_none_or(|(p, _)| *p != a_ptr) {
                if let Some((hp, r)) = host_obj
                    && hp == a_ptr
                {
                    *ra = Some((hp, r));
                } else {
                    *ra = None;
                }
            }
        }
        self.retained_tainted_navs
            .borrow_mut()
            .retain(|(p, _)| tainted.contains(p));
    }

    pub(super) fn emit(&self, event: BrowserEvent) {
        let on_event = &self.host.on_event;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_event(&event)));
    }

    pub(super) fn open_external(&self, url: &str) {
        let open = &self.host.open_external;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(url)));
    }

    /// Loads real file `path` through its pin's `hermes-preview:` URL (minting
    /// the pin's token on first use), as a host load, followed by `suffix`
    /// (a re-pinning link's `?query#fragment`, or `""`).
    pub(super) fn load_preview(
        &self,
        web_view: *mut AnyObject,
        path: &Path,
        suffix: &str,
    ) -> Result<(), LoadRefused> {
        let file = url::Url::from_file_path(path).map_err(|_| LoadRefused::FileNotAllowed)?;
        let pin = policy::file_pin_for(file.as_str(), &self.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        let url = self
            .gate
            .borrow_mut()
            .preview_url_with(path, &pin, suffix)
            .ok_or(LoadRefused::FileNotAllowed)?;
        // SAFETY: Invokes standard `WKWebView` load selectors with valid `NSString`/`NSURL` arguments on the main thread.
        unsafe {
            let u: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*ns_string(&url)];
            if u.is_null() {
                return Err(LoadRefused::FileNotAllowed);
            }
            let now = std::time::Instant::now();
            let cap_url = self
                .host_nav
                .borrow_mut()
                .begin_host_load_with_cap(&url_string(u), now);
            let cu: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*ns_string(&cap_url)];
            if cu.is_null() {
                self.host_nav.borrow_mut().clear_host_nav_state();
                self.sync_retained_navs();
                return Err(LoadRefused::FileNotAllowed);
            }
            self.sync_retained_navs();
            let req: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: cu];
            let nav: *mut AnyObject = msg_send![web_view, loadRequest: req];
            let retained_nav: Option<Retained<AnyObject>> = Retained::retain(nav);
            let nav_ptr = retained_nav
                .as_ref()
                .map(|r| Retained::as_ptr(r) as usize)
                .unwrap_or(0);
            let (keep_host, keep_approval) = {
                let mut hn = self.host_nav.borrow_mut();
                hn.finish_load_request(nav_ptr);
                (hn.host_nav_ptr, hn.approval_nav_ptr)
            };
            if let Some(r) = retained_nav {
                if keep_host == nav_ptr && nav_ptr != 0 {
                    *self.retained_host_nav.borrow_mut() = Some((nav_ptr, r.clone()));
                } else {
                    *self.retained_host_nav.borrow_mut() = None;
                }
                if keep_approval == nav_ptr && nav_ptr != 0 {
                    *self.retained_approval_nav.borrow_mut() = Some((nav_ptr, r));
                } else {
                    *self.retained_approval_nav.borrow_mut() = None;
                }
            } else {
                self.sync_retained_navs();
            }
            if trace_enabled() {
                let ns_s = url_string(u);
                let hn = self.host_nav.borrow();
                let ret_count = usize::from(self.retained_host_nav.borrow().is_some())
                    + usize::from(self.retained_approval_nav.borrow().is_some());
                trace_msg(format!(
                    "load_preview nav={nav:p} suffix={} eq_in={} loads={} host_nav={} retained={} committed={} url={}",
                    policy::redact_trace_suffix(suffix),
                    ns_s == url,
                    hn.host_loads.len(),
                    hn.host_nav_in_flight,
                    ret_count,
                    trace_url(&hn.committed_url),
                    trace_url(&ns_s)
                ));
            }
        }
        Ok(())
    }

    pub(super) fn reset_host_nav(&self) {
        self.host_nav.borrow_mut().clear_host_nav_state();
        self.sync_retained_navs();
    }

    pub(super) fn bump_host_generation(&self) {
        self.host_generation
            .set(self.host_generation.get().wrapping_add(1));
    }
}

pub(super) const STATE_IVAR: &CStr = c"wingsBrowserState";

/// # Safety
/// `this` is a `WingsBrowserDelegate` whose state is still set.
// SAFETY: Caller must pass a `WingsBrowserDelegate` whose `wingsBrowserState` ivar is null or a live `Box<Rc<Shared>>`.
pub(super) unsafe fn shared(this: &AnyObject) -> Option<Rc<Shared>> {
    let ivar = this.class().instance_variable(STATE_IVAR)?;
    // SAFETY: `STATE_IVAR` was registered on `WingsBrowserDelegate` with exact type `*mut c_void`.
    let raw = unsafe { *ivar.load::<*mut c_void>(this) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is checked non-null and remains a live `Box<Rc<Shared>>` on the main thread until `WkWebView::drop` clears it.
    Some(unsafe { &*raw.cast::<Rc<Shared>>() }.clone())
}

/// Returns `nonPersistentDataStore` when `ephemeral` is `true` (even on
/// macOS 14+). Otherwise returns the partition's persistent data store:
/// `dataStoreForIdentifier:` (macOS 14+) keyed by
/// [`policy::data_store_identifier`], falling back to the default store for
/// `PREVIEW_GUEST_PARTITION` and a non-persistent store for other profiles on
/// older macOS so profiles stay isolated.
pub(super) fn data_store_for(partition: &str, ephemeral: bool) -> Retained<AnyObject> {
    // SAFETY: Queries `WKWebsiteDataStore` on macOS using standard Foundation/WebKit selectors.
    unsafe {
        let cls = class!(WKWebsiteDataStore);
        if ephemeral {
            return msg_send![cls, nonPersistentDataStore];
        }
        let has_ids: Bool = msg_send![cls, respondsToSelector: sel!(dataStoreForIdentifier:)];
        if has_ids.as_bool() {
            let uuid: Allocated<AnyObject> = msg_send![class!(NSUUID), alloc];
            let uuid: Option<Retained<AnyObject>> = msg_send![uuid, initWithUUIDString: &*ns_string(&policy::data_store_identifier(partition))];
            if let Some(uuid) = uuid {
                return msg_send![cls, dataStoreForIdentifier: &*uuid];
            }
        }
        if partition == policy::PREVIEW_GUEST_PARTITION {
            msg_send![cls, defaultDataStore]
        } else {
            msg_send![cls, nonPersistentDataStore]
        }
    }
}

/// Returns `true` for the embedded Portal bridge script message handlers.
pub(super) fn is_portal_bridge_handler(name: &str) -> bool {
    name == crate::bridge::PORTAL_BRIDGE_HANDLER
        || name == crate::embed::PORTAL_EMBED_BRIDGE_HANDLER
}

/// Returns `true` when `url` begins with an `http:` or `https:` scheme
/// (matching `policy::decide_navigation_in_chain`'s scheme split so malformed
/// `http:...` targets are caught by the same gate).
pub(super) fn is_http_or_https(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        let s = scheme.trim();
        s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
    })
}

/// Parses `raw` into a canonical loopback `http://<host>:<port>` origin when
/// `raw` has no leading/trailing whitespace or ASCII control characters, uses
/// the `http` scheme, carries no userinfo, specifies an explicit non-zero port,
/// and targets `127.0.0.1` or `localhost`.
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

/// Returns `true` when `pinned` and `candidate` both parse to the exact same
/// canonical loopback HTTP portal origin (scheme `http`, host `127.0.0.1` or
/// `localhost`, and exact explicit port).
pub(super) fn is_allowed_portal_origin(pinned: &str, candidate: &str) -> bool {
    match (
        canonical_portal_origin(pinned),
        canonical_portal_origin(candidate),
    ) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    }
}

/// # Safety
/// `frame_info` must be a non-null, live `WKFrameInfo` pointer on the main thread.
// SAFETY: Caller must pass a non-null, live `WKFrameInfo` pointer on the main thread.
pub(super) unsafe fn frame_matches_portal_origin(frame_info: *mut AnyObject, pinned: &str) -> bool {
    // SAFETY: `frame_info` is a live `WKFrameInfo` per the caller contract.
    unsafe {
        let origin_obj: *mut AnyObject = msg_send![frame_info, securityOrigin];
        if origin_obj.is_null() {
            return false;
        }
        let proto_obj: *mut AnyObject = msg_send![origin_obj, protocol];
        let host_obj: *mut AnyObject = msg_send![origin_obj, host];
        let port: isize = msg_send![origin_obj, port];
        let (Some(proto), Some(host)) = (rust_opt_string(proto_obj), rust_opt_string(host_obj))
        else {
            return false;
        };
        let Some(port) = u16::try_from(port).ok().filter(|&p| p != 0) else {
            return false;
        };
        if !proto.eq_ignore_ascii_case("http")
            || !(host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
        {
            return false;
        }
        let origin = format!("http://{}:{port}", host.to_ascii_lowercase());
        if !is_allowed_portal_origin(pinned, &origin) {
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
        is_allowed_portal_origin(pinned, &req_url)
    }
}

#[cfg(test)]
mod tests {
    use super::{canonical_portal_origin, is_allowed_portal_origin, is_http_or_https};

    #[test]
    fn portal_origin_matches_exact_loopback_origin_only() {
        let pinned = "http://127.0.0.1:41937";
        assert_eq!(canonical_portal_origin(pinned).as_deref(), Some(pinned));
        assert!(is_allowed_portal_origin(pinned, "http://127.0.0.1:41937"));
        assert!(is_allowed_portal_origin(
            pinned,
            "http://127.0.0.1:41937/index.html?shell=redesign&win=secondary#/settings"
        ));
        assert!(is_allowed_portal_origin(
            "http://localhost:41937",
            "HTTP://LOCALHOST:41937/settings"
        ));

        for bad in [
            "",
            "http://127.0.0.1:41938",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:80",
            "https://127.0.0.1:41937",
            "http://localhost:41937",
            "http://[::1]:41937",
            "http://0.0.0.0:41937",
            "https://example.com",
            "http://127.0.0.1.evil.example:41937",
            "http://localhost.evil.example:41937",
            "http://user@127.0.0.1:41937",
            "http://127.0.0.1:41937@evil.example",
            "about:blank",
            "file:///index.html",
            "blob:http://127.0.0.1:41937/abc",
            "data:text/html,hi",
            "javascript:alert(1)",
            " http://127.0.0.1:41937",
            "http://127.0.0.1:41937 ",
            "http://127.0.0.1:41937\n",
            "http://127.0.0.1:41937\0",
        ] {
            assert!(!is_allowed_portal_origin(pinned, bad), "candidate={bad:?}");
        }
        assert!(!is_allowed_portal_origin(
            "https://example.com",
            "https://example.com"
        ));
        assert!(!is_allowed_portal_origin(
            "http://localhost:41937",
            "http://127.0.0.1:41937"
        ));
    }

    #[test]
    fn http_or_https_detects_web_schemes() {
        assert!(is_http_or_https("http://example.com"));
        assert!(is_http_or_https("HTTPS://example.com/a"));
        assert!(is_http_or_https("http:relative"));
        for other in [
            "",
            "about:blank",
            "file:///tmp/a",
            "blob:http://127.0.0.1:41937/x",
            "data:text/plain,hi",
            "javascript:void(0)",
            "mailto:user@example.com",
        ] {
            assert!(!is_http_or_https(other), "url={other:?}");
        }
    }
}
