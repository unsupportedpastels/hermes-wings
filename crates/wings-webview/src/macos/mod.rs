//! macOS backend: `WKWebView`, shown through `gpui::NativeView`.
//!
//! GPUI owns the view's frame, visibility and stacking: it puts the web view in
//! a clipping container below its own Metal-backed view and moves it to the
//! element's bounds every frame, so GPUI elements painted later cover the page.
//! Focus and key routing live in GPUI too (`NativeView` is `Focusable`;
//! `reserve_action` keeps app shortcuts ahead of the page).
//!
//! Desktop's rules ([`crate::policy`]) are enforced from WebKit's delegates:
//! - navigation: `WKNavigationDelegate` decide-policy calls ([`policy::decide_navigation`]);
//! - local files: never `loadFileURL:` (no WebKit read grant exists). They are
//!   served by a `WKURLSchemeHandler` for the private `hermes-preview:` scheme,
//!   one opaque origin per pin, which judges EVERY request (document, frame,
//!   script, image, style, media, fetch/XHR) with [`policy::open_preview_response`],
//!   like Desktop's per-request gate (Hermes Desktop (`preview-file-scope.ts:163-172`)).
//!   Files are streamed from a background queue one chunk (at most
//!   [`policy::OPEN_RANGE_CHUNK`]) at a time, the next read starting only after
//!   the last chunk was delivered; WebKit's task object is touched only on the
//!   main thread, never after `stopURLSchemeTask`;
//! - popups: `WKUIDelegate` `createWebView…` always returns nil;
//! - `_blank` handoff: an isolated-content-world script, like Desktop's guest preload;
//! - permissions: the media-capture delegate plus a page-world deny script; downloads: `WKDownload`
//!   with a host-chosen destination;
//! - website data: one persistent `WKWebsiteDataStore` per profile partition; print is stubbed;
//! - chrome state: key-value observation of the view's navigation properties.
//!
//! Every delegate callback is an `extern "C"` entry from Objective-C, so a panic there would abort
//! the process: every callback body (policy calls included) runs under `catch_unwind`, and a
//! decision or completion handler a panic skipped is answered with "cancel" exactly once.

mod delegates;
mod edit;
mod ffi;
#[path = "inline_preview.rs"]
mod inline_preview;
mod key_repeat;
mod nav_action;
mod panels;
mod parked;
mod plugin_overlay;
mod scheme;

pub(crate) use ffi::ns_string;
pub use ffi::{CgPoint, CgRect, CgSize, webkit_present};
pub(crate) use key_repeat::is_key_repeating;
pub(crate) use plugin_overlay::new_plugin_overlay;

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::rc::Rc;

use block2::RcBlock;
use gpui::{App, NativeView, Window};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};

use self::delegates::{delegate_class, read_nav_state, take_delegate_state};
use self::ffi::*;
use crate::backend::{BrowserHost, WebViewBackend, host_load_url};
use crate::events::{LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
use crate::guards::guard_real_web_view;
use crate::policy::{self, FilePin};

pub struct WkWebView {
    view: Retained<AnyObject>,
    delegate: Retained<AnyObject>,
    shared: Rc<Shared>,
    partition: String,
    parked: parked::Parked,
}

impl WkWebView {
    pub fn new(config: &WebViewConfig, host: BrowserHost) -> Self {
        Self::with_options(config, &WebViewInitOptions::default(), host)
    }

    pub fn with_options(
        config: &WebViewConfig,
        options: &WebViewInitOptions,
        host: BrowserHost,
    ) -> Self {
        guard_real_web_view("WkWebView::new");
        debug_assert_main_thread("WkWebView::with_options");
        let partition = options.resolve_partition(config);
        let is_portal = partition == crate::bridge::PORTAL_PARTITION;
        let allow_local_file_scheme = options.allow_local_file_scheme && !options.ephemeral;
        let is_inline_preview = options.is_inline_preview();
        let bridge_handlers = inline_preview::filter_bridge_handlers(&options.bridge_handlers);
        let shared = inline_preview::new_shared(
            host,
            bridge_handlers,
            is_portal,
            allow_local_file_scheme,
            is_inline_preview,
        );
        // SAFETY: Allocates and configures `WKWebView`, its configuration, scripts, and `WingsBrowserDelegate` on the main thread.
        unsafe {
            let cls = delegate_class();
            let delegate: Allocated<AnyObject> = msg_send![cls, alloc];
            let delegate: Retained<AnyObject> = msg_send![delegate, init];
            if let Some(ivar) = cls.instance_variable(STATE_IVAR) {
                ivar.load_ptr::<*mut c_void>(&delegate)
                    .write(Box::into_raw(Box::new(shared.clone())).cast());
            }

            let wk_config: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
            let _: () = msg_send![
                &*wk_config,
                setWebsiteDataStore: &*data_store_for(&partition, options.ephemeral)
            ];
            if allow_local_file_scheme {
                // Local files: served per request by the delegate's scheme handler.
                let _: () = msg_send![&*wk_config, setURLSchemeHandler: &*delegate, forURLScheme: &*ns_string(policy::PREVIEW_SCHEME)];
            }
            let prefs: Retained<AnyObject> = msg_send![&*wk_config, preferences];
            let _: () = msg_send![&*prefs, setJavaScriptCanOpenWindowsAutomatically: Bool::NO];
            let media = options.media_playback != crate::events::MediaPlayback::Off;
            inline_preview::configure_playback(&wk_config, &prefs, is_inline_preview, media);

            let ucc: Retained<AnyObject> = msg_send![&*wk_config, userContentController];
            inline_preview::add_policy_scripts(&ucc, is_portal && !is_inline_preview);
            for source in &options.user_scripts {
                let script: Allocated<AnyObject> = msg_send![class!(WKUserScript), alloc];
                let script: Retained<AnyObject> = msg_send![
                    script,
                    initWithSource: &*ns_string(source),
                    injectionTime: USER_SCRIPT_AT_DOCUMENT_START,
                    forMainFrameOnly: Bool::YES
                ];
                let _: () = msg_send![&*ucc, addUserScript: &*script];
            }
            for handler in &shared.bridge_handlers {
                let _: () = msg_send![
                    &*ucc,
                    addScriptMessageHandler: &*delegate,
                    name: &*ns_string(handler)
                ];
            }
            if !is_inline_preview {
                let world: Retained<AnyObject> =
                    msg_send![class!(WKContentWorld), worldWithName: &*ns_string(HANDOFF_WORLD)];
                let script: Allocated<AnyObject> = msg_send![class!(WKUserScript), alloc];
                let script: Retained<AnyObject> = msg_send![
                    script,
                    initWithSource: &*ns_string(policy::BLANK_LINK_HANDOFF_SCRIPT),
                    injectionTime: USER_SCRIPT_AT_DOCUMENT_START,
                    // Desktop's guest preload runs in the main frame only (no
                    // `nodeIntegrationInSubFrames` under `desktop main-process ` or `src/`).
                    forMainFrameOnly: Bool::new(policy::HANDOFF_MAIN_FRAME_ONLY),
                    inContentWorld: &*world
                ];
                let _: () = msg_send![&*ucc, addUserScript: &*script];
                let _: () = msg_send![&*ucc, addScriptMessageHandler: &*delegate, contentWorld: &*world, name: &*ns_string(EXTERNAL_HANDLER)];
            }

            let frame = CgRect {
                origin: CgPoint::default(),
                size: CgSize {
                    width: 100.0,
                    height: 100.0,
                },
            };
            let view: Allocated<AnyObject> = msg_send![class!(WKWebView), alloc];
            let view: Retained<AnyObject> =
                msg_send![view, initWithFrame: frame, configuration: &*wk_config];
            let _: () = msg_send![&*view, setNavigationDelegate: &*delegate];
            let _: () = msg_send![&*view, setUIDelegate: &*delegate];
            let _: () = msg_send![&*view, setAllowsBackForwardNavigationGestures: Bool::NO];
            // Web Inspector (Desktop "Open preview DevTools") starts off; only the
            // explicit action turns it on (`set_inspectable`,
            // `src/app/chat/right-rail/preview-pane.tsx:852-860`).
            if responds(Retained::as_ptr(&view), sel!(setInspectable:)) {
                let _: () = msg_send![
                    &*view,
                    setInspectable: Bool::new(policy::INSPECTABLE_BY_DEFAULT)
                ];
            }
            if is_portal || is_inline_preview {
                inline_preview::configure_transparent_appearance(&view, is_portal);
            }
            for key in OBSERVED_KEYS {
                let _: () = msg_send![
                    &*view,
                    addObserver: &*delegate,
                    forKeyPath: &*ns_string(key),
                    options: KVO_NEW,
                    context: ptr::null_mut::<c_void>()
                ];
            }
            *shared.nav.borrow_mut() = read_nav_state(&shared, Retained::as_ptr(&view) as *mut _);
            Self {
                view,
                delegate,
                shared,
                partition,
                parked: parked::Parked::default(),
            }
        }
    }

    /// Hands the view to GPUI. Drop every clone of the returned handle to
    /// detach it from the window.
    pub fn attach(&self, window: &mut Window, cx: &mut App) -> Result<NativeView, String> {
        // SAFETY: `self.view` is a live `WKWebView` (`NSView` subclass) attached to the GPUI window on the main thread.
        unsafe { NativeView::new(NonNull::from(&*self.view).cast::<c_void>(), window, cx) }
            .map_err(|e| e.to_string())
    }

    /// The `WKWebView` object, for native harnesses.
    pub fn object(&self) -> &AnyObject {
        &self.view
    }

    /// Whether Web Inspector is on (`isInspectable`; false before macOS 13.3).
    pub fn is_inspectable(&self) -> bool {
        if !responds(Retained::as_ptr(&self.view), sel!(isInspectable)) {
            return false;
        }
        // SAFETY: `self.view` is a retained `WKWebView` checked with `respondsToSelector:` for `isInspectable`.
        let on: Bool = unsafe { msg_send![&*self.view, isInspectable] };
        on.as_bool()
    }

    /// The URL WebKit really holds (`hermes-preview:` for local files), for
    /// native harnesses; the chrome uses [`WebViewBackend::nav_state`].
    pub fn raw_url(&self) -> String {
        // SAFETY: Web view pointer is a live `WKWebView` accessed on the main thread.
        unsafe {
            let u: *mut AnyObject = msg_send![&*self.view, URL];
            url_string(u)
        }
    }

    /// Native harnesses only: whether a document approval is currently pending
    /// (boolean only, so no internal URL or token leaves the view).
    #[doc(hidden)]
    pub fn harness_has_pending_approval(&self) -> bool {
        self.shared.host_nav.borrow().approval.pending().is_some()
    }

    /// Native harnesses only: number of retained `WKNavigation` slots held
    /// by `Shared` (host + approval + tainted redirect navigations).
    #[doc(hidden)]
    pub fn harness_retained_nav_count(&self) -> usize {
        usize::from(self.shared.retained_host_nav.borrow().is_some())
            + usize::from(self.shared.retained_approval_nav.borrow().is_some())
            + self.shared.retained_tainted_navs.borrow().len()
    }

    /// Native harnesses only: pointer of the currently retained host
    /// `WKNavigation`, or 0 when idle.
    #[doc(hidden)]
    pub fn harness_retained_host_nav_ptr(&self) -> usize {
        self.shared
            .retained_host_nav
            .borrow()
            .as_ref()
            .map(|(p, _)| *p)
            .unwrap_or(0)
    }

    /// Native harnesses only: raw pointer to the currently retained host
    /// `WKNavigation` object (for attaching an ObjC dealloc witness), or null.
    #[doc(hidden)]
    pub fn harness_retained_host_nav_object(&self) -> *mut AnyObject {
        self.shared
            .retained_host_nav
            .borrow()
            .as_ref()
            .map(|(_, r)| Retained::as_ptr(r) as *mut AnyObject)
            .unwrap_or(ptr::null_mut())
    }

    /// Native harnesses only: whether `HostNavTracker::host_nav_in_flight` is set.
    #[doc(hidden)]
    pub fn harness_host_nav_in_flight(&self) -> bool {
        self.shared.host_nav.borrow().host_nav_in_flight
    }

    /// Native harnesses only: advance past `HOST_NAV_TIMEOUT` to verify
    /// `expire_if_stale` does not release retained `WKNavigation` objects.
    #[doc(hidden)]
    pub fn harness_expire_host_nav_now(&self) {
        let _ = self
            .shared
            .host_nav
            .borrow_mut()
            .expire_if_stale(std::time::Instant::now() + policy::HOST_NAV_TIMEOUT);
        self.shared.sync_retained_navs();
    }

    /// Native harnesses only: renders `html` as if served from `base_url`, so
    /// a check can use a secure origin or a site's cookie jar. Never use it for
    /// untrusted HTML: the page acts as `base_url`'s origin. The pane uses
    /// [`WebViewBackend::load_html`], which has no base.
    #[doc(hidden)]
    pub fn harness_load_html_at(&mut self, html: &str, base_url: &str) {
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().begin_non_local_load();
        self.shared.sync_retained_navs();
        // SAFETY: Invokes documented Objective-C/WebKit FFI selectors with live pointers on the main thread.
        unsafe {
            let base: *mut AnyObject =
                msg_send![class!(NSURL), URLWithString: &*ns_string(base_url)];
            let _: *mut AnyObject =
                msg_send![&*self.view, loadHTMLString: &*ns_string(html), baseURL: base];
        }
    }

    /// The view's frame in window points and whether it is attached.
    pub fn frame_in_window(&self) -> (CgRect, bool) {
        // SAFETY: Retained `WKWebView` is queried/driven via AppKit selectors on the main thread.
        unsafe {
            let bounds: CgRect = msg_send![&*self.view, bounds];
            let r: CgRect =
                msg_send![&*self.view, convertRect: bounds, toView: ptr::null::<AnyObject>()];
            let sup: *mut AnyObject = msg_send![&*self.view, superview];
            (r, !sup.is_null())
        }
    }

    /// Renders the page to a PNG at `path` (`takeSnapshotWithConfiguration`).
    pub fn snapshot_png(&self, path: &Path, done: Box<dyn FnOnce(Result<(), String>)>) {
        let path = path.to_path_buf();
        let done = RefCell::new(Some(done));
        let block = RcBlock::new(move |image: *mut AnyObject, error: *mut AnyObject| {
            guarded(|| {
                // SAFETY: Completion-block pointers are null or valid Objective-C objects passed by WebKit.
                let result = unsafe {
                    if image.is_null() {
                        let d: *mut AnyObject = if error.is_null() {
                            ptr::null_mut()
                        } else {
                            msg_send![error, localizedDescription]
                        };
                        Err(rust_string(d))
                    } else {
                        let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
                        let rep: *mut AnyObject = if tiff.is_null() {
                            ptr::null_mut()
                        } else {
                            msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff]
                        };
                        let png: *mut AnyObject = if rep.is_null() {
                            ptr::null_mut()
                        } else {
                            let dict: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
                            msg_send![rep, representationUsingType: 4usize, properties: dict]
                        };
                        if png.is_null() {
                            Err("snapshot encoding failed".into())
                        } else {
                            let ok: Bool = msg_send![png, writeToFile: &*ns_string(&path.to_string_lossy()), atomically: Bool::YES];
                            if ok.as_bool() {
                                Ok(())
                            } else {
                                Err("write failed".into())
                            }
                        }
                    }
                };
                if let Some(done) = done.borrow_mut().take() {
                    done(result);
                }
            })
        });
        // SAFETY: `self.view` is a retained `WKWebView` and `block` is a valid `RcBlock` completion handler.
        unsafe {
            let _: () = msg_send![&*self.view, takeSnapshotWithConfiguration: ptr::null::<AnyObject>(), completionHandler: &*block];
        }
    }
}

impl Drop for WkWebView {
    fn drop(&mut self) {
        debug_assert_main_thread("WkWebView::drop");
        self.shared.host_nav.borrow_mut().reset();
        self.shared.sync_retained_navs();
        // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView`
        // selectors on the main thread; clearing `STATE_IVAR` and detaching KVO/delegates
        // before `stopLoading` prevents synchronous re-entry into `BrowserHost::on_event`.
        unsafe {
            take_delegate_state(&self.delegate);
            for key in OBSERVED_KEYS {
                let _: () = msg_send![
                    &*self.view,
                    removeObserver: &*self.delegate,
                    forKeyPath: &*ns_string(key),
                    context: ptr::null_mut::<c_void>()
                ];
            }
            let _: () = msg_send![&*self.view, setNavigationDelegate: ptr::null::<AnyObject>()];
            let _: () = msg_send![&*self.view, setUIDelegate: ptr::null::<AnyObject>()];
            let _: () = msg_send![&*self.view, stopLoading];
            let config: *mut AnyObject = msg_send![&*self.view, configuration];
            let ucc: *mut AnyObject = msg_send![config, userContentController];
            if !self.shared.is_inline_preview {
                // Remove handlers registered in HANDOFF_WORLD as well as pageWorld (L6).
                let world: Retained<AnyObject> =
                    msg_send![class!(WKContentWorld), worldWithName: &*ns_string(HANDOFF_WORLD)];
                let _: () = msg_send![ucc, removeAllScriptMessageHandlersFromContentWorld: &*world];
            }
            for handler in &self.shared.bridge_handlers {
                let _: () = msg_send![ucc, removeScriptMessageHandlerForName: &*ns_string(handler)];
            }
            let _: () = msg_send![ucc, removeAllScriptMessageHandlers];
            let _: () = msg_send![ucc, removeAllUserScripts];
        }
    }
}

impl WebViewBackend for WkWebView {
    fn release_witness(&self) -> Option<crate::host::ReleaseWitness> {
        let view = objc2::rc::Weak::from_retained(&self.view);
        Some(Box::new(move || view.load().is_none()))
    }
    fn set_parked(&mut self, parked: bool) {
        debug_assert_main_thread("WkWebView::set_parked");
        self.parked.set(&self.view, parked);
    }
    fn set_corner_clip(&mut self, radius_pt: f32, mask: crate::events::CornerMask) {
        debug_assert_main_thread("WkWebView::set_corner_clip");
        // SAFETY: `self.view` is a retained `WKWebView` updated on the main AppKit thread.
        unsafe {
            inline_preview::sync_corner_clip(&self.view, &self.shared.corner_clip, radius_pt, mask)
        };
    }
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused> {
        let url = host_load_url(url)?;
        if self.shared.is_inline_preview && !crate::events::is_inline_preview_blank_url(&url) {
            return Err(LoadRefused::UnsupportedScheme);
        }
        let next_portal_origin = if self.shared.is_portal && url != "about:blank" {
            Some(canonical_portal_origin(&url).ok_or(LoadRefused::UnsupportedScheme)?)
        } else {
            None
        };
        let u_str = ns_string(&url);
        let u: Option<Retained<AnyObject>> = {
            // SAFETY: `NSURL::URLWithString:` is invoked with a valid retained `NSString` on the main thread.
            unsafe { msg_send![class!(NSURL), URLWithString: &*u_str] }
        };
        let Some(u) = u else {
            return Err(LoadRefused::UnsupportedScheme);
        };
        *self.shared.portal_origin.borrow_mut() = next_portal_origin;
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().begin_non_local_load();
        self.shared.sync_retained_navs();
        // SAFETY: `u` is a retained non-null `NSURL` and `self.view` is a live `WKWebView` on the main thread.
        unsafe {
            let req: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: &*u];
            let _: *mut AnyObject = msg_send![&*self.view, loadRequest: req];
        }
        Ok(())
    }

    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused> {
        if !self.shared.allow_local_file_scheme {
            return Err(LoadRefused::FileNotAllowed);
        }
        let real = policy::real_local_path(path_or_url, &self.shared.host.file_scope)
            .ok_or(LoadRefused::FileNotAllowed)?;
        self.shared.bump_host_generation();
        self.shared
            .load_preview(Retained::as_ptr(&self.view) as *mut _, &real, "")
            .inspect(|()| *self.shared.portal_origin.borrow_mut() = None)
    }

    fn load_html(&mut self, html: &str) {
        *self.shared.portal_origin.borrow_mut() = None;
        self.shared.bump_host_generation();
        self.shared.host_nav.borrow_mut().begin_non_local_load();
        self.shared.sync_retained_navs();
        // SAFETY: Invokes standard `WKWebView` load selectors with valid `NSString`/`NSURL` arguments on the main thread.
        unsafe {
            // No base URL: the page gets no site's origin and no file access.
            let _: *mut AnyObject = msg_send![&*self.view, loadHTMLString: &*ns_string(html), baseURL: ptr::null::<AnyObject>()];
        }
    }

    fn set_inspectable(&mut self, on: bool) {
        if responds(Retained::as_ptr(&self.view), sel!(setInspectable:)) {
            // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView` selectors on the main thread.
            unsafe {
                let _: () = msg_send![&*self.view, setInspectable: Bool::new(on)];
            }
        }
    }

    fn go_back(&mut self) {
        self.shared.bump_host_generation();
        self.shared.reset_host_nav();
        // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView` selectors on the main thread.
        unsafe {
            let _: *mut AnyObject = msg_send![&*self.view, goBack];
        }
    }
    fn go_forward(&mut self) {
        self.shared.bump_host_generation();
        self.shared.reset_host_nav();
        // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView` selectors on the main thread.
        unsafe {
            let _: *mut AnyObject = msg_send![&*self.view, goForward];
        }
    }
    fn reload(&mut self) {
        self.shared.bump_host_generation();
        self.shared.reset_host_nav();
        // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView` selectors on the main thread.
        unsafe {
            let _: *mut AnyObject = msg_send![&*self.view, reload];
        }
    }
    fn stop(&mut self) {
        self.shared.bump_host_generation();
        self.shared.reset_host_nav();
        // SAFETY: `self.view` is a retained `WKWebView` driven via standard `WKWebView` selectors on the main thread.
        unsafe {
            let _: () = msg_send![&*self.view, stopLoading];
        }
    }

    /// The state KVO last reported.
    fn nav_state(&self) -> NavState {
        self.shared.nav.borrow().clone()
    }

    fn file_pin(&self) -> Option<FilePin> {
        self.shared.gate.borrow().pin().cloned()
    }

    fn partition(&self) -> String {
        self.partition.clone()
    }

    fn edit_command(&mut self, command: crate::EditCommand) -> Result<(), String> {
        debug_assert_main_thread("WkWebView::edit_command");
        edit::run(&self.view, command)
    }

    fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>) {
        debug_assert_main_thread("WkWebView::evaluate_script");
        let done = RefCell::new(Some(done));
        let block = RcBlock::new(move |result: *mut AnyObject, error: *mut AnyObject| {
            guarded(|| {
                // SAFETY: Completion-block pointers are null or valid Objective-C objects passed by WebKit.
                let r = unsafe {
                    if !error.is_null() {
                        let d: *mut AnyObject = msg_send![error, localizedDescription];
                        Err(rust_string(d))
                    } else if result.is_null() {
                        Ok(String::new())
                    } else {
                        let is_str: Bool = msg_send![result, isKindOfClass: class!(NSString)];
                        if is_str.as_bool() {
                            Ok(rust_string(result))
                        } else {
                            let d: *mut AnyObject = msg_send![result, description];
                            Ok(rust_string(d))
                        }
                    }
                };
                if let Some(done) = done.borrow_mut().take() {
                    done(r);
                }
            })
        });
        // SAFETY: `self.view` is a retained `WKWebView` and `block` is a valid `RcBlock` completion handler.
        unsafe {
            let _: () = msg_send![&*self.view, evaluateJavaScript: &*ns_string(script), completionHandler: &*block];
        }
    }
}

/// The platform save dialog for a page download, opened at the plan's default
/// path. Desktop's guests get Hermes Desktop's save prompt (no preview `will-download`
/// handler; Hermes Desktop (`main.ts:6555-6583`) is the default-session shape).
pub fn run_save_panel(plan: &policy::DownloadPlan) -> Option<PathBuf> {
    guard_real_web_view("save panel");
    debug_assert_main_thread("run_save_panel");
    // SAFETY: Creates and presents AppKit's `NSSavePanel` on the main thread using valid retained arguments.
    unsafe {
        let panel: *mut AnyObject = msg_send![class!(NSSavePanel), savePanel];
        if panel.is_null() {
            return None;
        }
        if let Some(dir) = plan.default_path.parent()
            && !dir.as_os_str().is_empty()
        {
            let _: () = msg_send![panel, setDirectoryURL: &*file_url(dir)];
        }
        let name = plan
            .default_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _: () = msg_send![panel, setNameFieldStringValue: &*ns_string(&name)];
        let response: isize = msg_send![panel, runModal];
        if response != 1 {
            return None;
        }
        let url: *mut AnyObject = msg_send![panel, URL];
        if url.is_null() {
            return None;
        }
        let path: *mut AnyObject = msg_send![url, path];
        Some(PathBuf::from(rust_string(path)))
    }
}

/// Asks AppKit to display GPUI's layer now, which runs GPUI's frame callback.
/// Native harnesses use this to draw a window that is never ordered on screen
/// (GPUI's display link only runs while a window is visible).
///
/// # Safety
/// `gpui_view` is the window's live GPUI `NSView`; call on the main thread
/// outside any GPUI update.
// SAFETY: Caller must pass a live `NSView` pointer on the main AppKit thread outside an active GPUI update.
pub unsafe fn force_frame(gpui_view: *mut AnyObject) {
    // SAFETY: `gpui_view` is a live `NSView` pointer per `force_frame`'s safety contract, on the main thread.
    unsafe {
        let layer: *mut AnyObject = msg_send![gpui_view, layer];
        let _: () = msg_send![layer, setNeedsDisplay];
        let _: () = msg_send![layer, displayIfNeeded];
    }
}

/// The window's GPUI `NSView`.
pub fn gpui_view(window: &Window) -> Option<*mut AnyObject> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr().cast()),
        _ => None,
    }
}

/// Sends a left click at `point` (view coordinates, top-left origin) to the web
/// view as real AppKit events, which the page sees as a trusted click. For
/// native harnesses only.
pub fn harness_click(web: &WkWebView, point: CgPoint) {
    // SAFETY: Retained `WKWebView` is queried/driven via AppKit selectors on the main thread.
    unsafe {
        let win: *mut AnyObject = msg_send![&*web.view, window];
        let number: isize = msg_send![win, windowNumber];
        let bounds: CgRect = msg_send![&*web.view, bounds];
        let flipped: Bool = msg_send![&*web.view, isFlipped];
        let local = if flipped.as_bool() {
            point
        } else {
            CgPoint {
                x: point.x,
                y: bounds.size.height - point.y,
            }
        };
        let in_window: CgPoint =
            msg_send![&*web.view, convertPoint: local, toView: ptr::null::<AnyObject>()];
        for kind in [1usize, 2usize] {
            let event: *mut AnyObject = msg_send![
                class!(NSEvent),
                mouseEventWithType: kind,
                location: in_window,
                modifierFlags: 0usize,
                timestamp: 0.0f64,
                windowNumber: number,
                context: ptr::null::<AnyObject>(),
                eventNumber: 0isize,
                clickCount: 1isize,
                pressure: 1.0f32
            ];
            if kind == 1 {
                let _: () = msg_send![&*web.view, mouseDown: event];
            } else {
                let _: () = msg_send![&*web.view, mouseUp: event];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use objc2::runtime::{AnyClass, ClassBuilder, Sel};

    use super::*;

    extern "C" fn nil_absolute_string(_this: &AnyObject, _: Sel) -> *mut AnyObject {
        ptr::null_mut()
    }

    fn fake_nil_abs_url_class() -> &'static AnyClass {
        static CLS: OnceLock<&'static AnyClass> = OnceLock::new();
        CLS.get_or_init(|| {
            let mut b = ClassBuilder::new(c"WingsNilAbsStringTestUrl", class!(NSObject)).unwrap();
            // SAFETY: Registers `extern "C"` method implementations matching the corresponding Objective-C selector signatures.
            unsafe {
                b.add_method(
                    sel!(absoluteString),
                    nil_absolute_string as extern "C" fn(_, _) -> _,
                );
            }
            b.register()
        })
    }

    #[test]
    fn r15_b5_url_opt_string_fails_closed_on_nil_absolute_string() {
        // SAFETY: Test constructs valid Objective-C `NSURL` and fake-subclass instances and verifies null handling.
        unsafe {
            assert_eq!(url_opt_string(ptr::null_mut()), None);
            assert!(policy::subframe_target_prev_opt_taints(
                Some(false),
                url_opt_string(ptr::null_mut()).as_deref(),
            ));

            let fake: Retained<AnyObject> = msg_send![fake_nil_abs_url_class(), new];
            let got = url_opt_string(Retained::as_ptr(&fake) as *mut AnyObject);
            assert_eq!(
                got, None,
                "nil absoluteString must map to None, not Some(\"\")"
            );
            assert!(policy::subframe_target_prev_opt_taints(
                Some(false),
                got.as_deref()
            ));

            let empty_ns: Allocated<AnyObject> = msg_send![class!(NSURL), alloc];
            let empty_ns: Retained<AnyObject> =
                msg_send![empty_ns, initWithString: &*ns_string("")];
            let got_empty = url_opt_string(Retained::as_ptr(&empty_ns) as *mut AnyObject);
            assert_eq!(got_empty.as_deref(), Some(""));
            assert!(!policy::subframe_target_prev_opt_taints(
                Some(false),
                got_empty.as_deref()
            ));

            let blank: Retained<AnyObject> =
                msg_send![class!(NSURL), URLWithString: &*ns_string("about:blank")];
            assert_eq!(
                url_opt_string(Retained::as_ptr(&blank) as *mut AnyObject).as_deref(),
                Some("about:blank")
            );
        }
    }

    #[test]
    fn delegate_dealloc_frees_state_without_double_free() {
        let cls = delegate_class();
        let ivar = cls.instance_variable(STATE_IVAR).unwrap();
        let make_state = || {
            inline_preview::new_shared(
                BrowserHost::recording(Default::default(), Default::default(), None),
                Vec::new(),
                false,
                true,
                false,
            )
        };
        // SAFETY: Allocates headless `WingsBrowserDelegate` instances (NSObject subclass)
        // and exercises `STATE_IVAR` teardown on null, uncleared, and pre-cleared paths.
        unsafe {
            let empty: Retained<AnyObject> = msg_send![cls, new];
            drop(empty);

            let owned = make_state();
            let weak = Rc::downgrade(&owned);
            let delegate: Retained<AnyObject> = msg_send![cls, new];
            ivar.load_ptr::<*mut c_void>(&delegate)
                .write(Box::into_raw(Box::new(owned)).cast());
            assert_eq!(weak.strong_count(), 1);
            drop(delegate);
            assert_eq!(weak.strong_count(), 0);

            let cleared = make_state();
            let weak_cleared = Rc::downgrade(&cleared);
            let delegate: Retained<AnyObject> = msg_send![cls, new];
            ivar.load_ptr::<*mut c_void>(&delegate)
                .write(Box::into_raw(Box::new(cleared)).cast());
            take_delegate_state(&delegate);
            assert_eq!(weak_cleared.strong_count(), 0);
            drop(delegate);
        }
    }
}
