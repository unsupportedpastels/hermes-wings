//! Transparent, click-through container above GPUI's view for the plugin page.
//!
//! The container is a sibling placed above the `NSView` GPUI draws in. AppKit asks it
//! first where a mouse event goes: outside the clickable areas it answers "nowhere",
//! so clicks, scrolling, text selection, drag and drop and tooltips reach GPUI's view as
//! if the container were not there. A press inside an area goes to the web view, and
//! AppKit then delivers the drag and release that follow to it as well.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use block2::RcBlock;
use gpui::{Bounds, Pixels, Window};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::ffi::{CgPoint, CgRect, CgSize, debug_assert_main_thread, guarded};
use super::{WkWebView, inline_preview};
use crate::backend::BrowserHost;
use crate::events::{WebViewConfig, WebViewInitOptions};
use crate::plugin_overlay::{
    OverlayVisibility, PluginOverlayError, PluginOverlayLayer, PluginOverlayWebView, region_hit,
};

const LAYER_IVAR: &std::ffi::CStr = c"wingsPluginOverlayState";
const NS_WINDOW_ABOVE: isize = 1;
const NS_VIEW_WIDTH_SIZABLE: usize = 2;
const NS_VIEW_HEIGHT_SIZABLE: usize = 16;
const NS_EVENT_LEFT_MOUSE_DOWN: usize = 1;
const NS_EVENT_MASK_KEY_DOWN: u64 = 1 << 10;
const NS_MODIFIER_CONTROL: usize = 1 << 18;
const NS_MODIFIER_COMMAND: usize = 1 << 20;

#[derive(Default)]
struct LayerState {
    shown: Cell<bool>,
    regions: RefCell<Vec<[f32; 4]>>,
    last_press: Cell<Option<Instant>>,
}

/// # Safety
/// `view` must be a live `WingsPluginOverlayView` on the main thread.
// SAFETY: The caller passes a live `WingsPluginOverlayView` on the main thread.
unsafe fn layer_state(view: &AnyObject) -> Option<Rc<LayerState>> {
    let ivar = view.class().instance_variable(LAYER_IVAR)?;
    // SAFETY: The ivar is null or a `Box<Rc<LayerState>>` owned by this live view.
    unsafe {
        let raw = *ivar.load::<*mut c_void>(view);
        raw.cast::<Rc<LayerState>>().as_ref().cloned()
    }
}

/// # Safety
/// `view` must be a live `WingsPluginOverlayView` on the main thread.
// SAFETY: The caller passes a live `WingsPluginOverlayView` on the main thread.
unsafe fn take_layer_state(view: &AnyObject) {
    let Some(ivar) = view.class().instance_variable(LAYER_IVAR) else {
        return;
    };
    // SAFETY: The ivar is null or a pointer from `Box::into_raw`; it is cleared before
    // the box is dropped, so it is freed once.
    unsafe {
        let slot = ivar.load_ptr::<*mut c_void>(view);
        let raw = ptr::replace(slot, ptr::null_mut());
        if !raw.is_null() {
            drop(Box::from_raw(raw.cast::<Rc<LayerState>>()));
        }
    }
}

extern "C" fn dealloc(this: NonNull<AnyObject>, _: Sel) {
    guarded(|| {
        // SAFETY: `this` is being deallocated and the reference ends before `[super dealloc]`.
        unsafe { take_layer_state(this.as_ref()) };
    });
    // SAFETY: The class directly subclasses `NSView`, and the runtime calls `dealloc` once.
    unsafe {
        let _: () = msg_send![super(this, class!(NSView)), dealloc];
    }
}

/// Web pages measure from the top left, and so does this view.
extern "C" fn is_flipped(_: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

extern "C" fn hit_test(this: &AnyObject, _: Sel, point: CgPoint) -> *mut AnyObject {
    let mut target: *mut AnyObject = ptr::null_mut();
    guarded(|| {
        // SAFETY: `this` is a live overlay view asked by AppKit on the main thread, and
        // `point` is in its superview's coordinates.
        unsafe {
            let Some(state) = layer_state(this).filter(|s| s.shown.get()) else {
                return;
            };
            let superview: *mut AnyObject = msg_send![this, superview];
            let local: CgPoint = msg_send![this, convertPoint: point, fromView: superview];
            if !region_hit(&state.regions.borrow(), local.x as f32, local.y as f32) {
                return;
            }
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let event: *mut AnyObject = msg_send![app, currentEvent];
            if !event.is_null() {
                let kind: usize = msg_send![event, type];
                if kind == NS_EVENT_LEFT_MOUSE_DOWN {
                    state.last_press.set(Some(Instant::now()));
                }
            }
            target = msg_send![super(this, class!(NSView)), hitTest: point];
        }
    });
    target
}

fn overlay_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut b =
            ClassBuilder::new(c"WingsPluginOverlayView", class!(NSView)).expect("registered once");
        b.add_ivar::<*mut c_void>(LAYER_IVAR);
        // SAFETY: Each function matches the signature of its Objective-C selector.
        unsafe {
            b.add_method(sel!(dealloc), dealloc as extern "C" fn(_, _));
            b.add_method(sel!(isFlipped), is_flipped as extern "C" fn(_, _) -> _);
            b.add_method(sel!(hitTest:), hit_test as extern "C" fn(_, _, _) -> _);
        }
        b.register()
    })
}

/// Whether first responder is `container` or a view inside it.
///
/// # Safety
/// `container` must be a live `NSView` on the main thread.
// SAFETY: The caller passes a live `NSView` on the main thread.
unsafe fn first_responder_in(container: &AnyObject) -> Option<*mut AnyObject> {
    // SAFETY: AppKit selectors on live objects; a null window or responder is checked.
    unsafe {
        let window: *mut AnyObject = msg_send![container, window];
        if window.is_null() {
            return None;
        }
        let current: *mut AnyObject = msg_send![window, firstResponder];
        if current.is_null() {
            return None;
        }
        let is_view: Bool = msg_send![current, isKindOfClass: class!(NSView)];
        if !is_view.as_bool() {
            return None;
        }
        let inside: Bool = msg_send![current, isDescendantOf: container];
        inside.as_bool().then_some(current)
    }
}

/// Sends plain keys straight to the page while it has keyboard input.
///
/// AppKit may offer arrows and Escape as key equivalents, and GPUI's view answers those
/// even when it is not first responder. Keys held with Command or Control are left
/// alone, so app shortcuts keep working.
///
/// # Safety
/// `container` must be a live `NSView` on the main thread.
// SAFETY: The caller passes a live `NSView` on the main thread.
unsafe fn monitor_keys(container: &Retained<AnyObject>) -> *mut AnyObject {
    let view = container.clone();
    let block = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
        let mut rest = event;
        guarded(|| {
            // SAFETY: AppKit passes a live key event on the main thread, and `view` is retained.
            unsafe {
                let flags: usize = msg_send![event, modifierFlags];
                let event_window: *mut AnyObject = msg_send![event, window];
                let window: *mut AnyObject = msg_send![&*view, window];
                if flags & (NS_MODIFIER_CONTROL | NS_MODIFIER_COMMAND) != 0
                    || event_window != window
                {
                    return;
                }
                if let Some(responder) = first_responder_in(&view) {
                    rest = ptr::null_mut();
                    let _: () = msg_send![responder, keyDown: event];
                }
            }
        });
        rest
    });
    // SAFETY: The block matches the handler type, and AppKit copies it.
    unsafe {
        msg_send![class!(NSEvent), addLocalMonitorForEventsMatchingMask: NS_EVENT_MASK_KEY_DOWN, handler: &*block]
    }
}

struct MacPluginOverlay {
    container: Retained<AnyObject>,
    web_view: Retained<AnyObject>,
    gpui_view: Retained<AnyObject>,
    key_monitor: Option<Retained<AnyObject>>,
    state: Rc<LayerState>,
    frame: Option<CgRect>,
    corner_clip: Cell<Option<(u32, crate::events::CornerMask)>>,
}

impl MacPluginOverlay {
    fn attach(web_view: Retained<AnyObject>, window: &Window) -> Result<Self, String> {
        debug_assert_main_thread("MacPluginOverlay::attach");
        let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return Err("the window has no AppKit view".into());
        };
        // SAFETY: The handle names GPUI's live `NSView`. Every selector below is a
        // documented AppKit call on live objects on the main thread.
        unsafe {
            let gpui_view = Retained::retain(handle.ns_view.as_ptr().cast::<AnyObject>())
                .ok_or("the window has no AppKit view")?;
            let superview: *mut AnyObject = msg_send![&*gpui_view, superview];
            if superview.is_null() {
                return Err("the window view is detached".into());
            }
            let cls = overlay_class();
            let frame: CgRect = msg_send![&*gpui_view, frame];
            let container: Allocated<AnyObject> = msg_send![cls, alloc];
            let container: Retained<AnyObject> = msg_send![container, initWithFrame: frame];
            let state = Rc::new(LayerState::default());
            if let Some(ivar) = cls.instance_variable(LAYER_IVAR) {
                ivar.load_ptr::<*mut c_void>(&container)
                    .write(Box::into_raw(Box::new(Rc::clone(&state))).cast());
            }
            let _: () = msg_send![&*container, setWantsLayer: Bool::YES];
            let _: () = msg_send![&*container, setAlphaValue: 0.0f64];
            let bounds: CgRect = msg_send![&*container, bounds];
            let _: () = msg_send![&*web_view, setFrame: bounds];
            let mask = NS_VIEW_WIDTH_SIZABLE | NS_VIEW_HEIGHT_SIZABLE;
            let _: () = msg_send![&*web_view, setAutoresizingMask: mask];
            let _: () = msg_send![&*container, addSubview: &*web_view];
            let _: () = msg_send![superview, addSubview: &*container, positioned: NS_WINDOW_ABOVE, relativeTo: &*gpui_view];
            let key_monitor = Retained::retain(monitor_keys(&container));
            Ok(Self {
                container,
                web_view,
                gpui_view,
                key_monitor,
                state,
                frame: None,
                corner_clip: Cell::new(None),
            })
        }
    }

    fn focus(&self, view: &AnyObject) {
        // SAFETY: Both views are retained and live on the main thread.
        unsafe {
            let window: *mut AnyObject = msg_send![&*self.container, window];
            if !window.is_null() {
                let _: Bool = msg_send![window, makeFirstResponder: view];
            }
        }
    }
}

impl PluginOverlayLayer for MacPluginOverlay {
    fn set_frame(&mut self, frame: Bounds<Pixels>) {
        let (x, y) = (f64::from(frame.origin.x), f64::from(frame.origin.y));
        let (width, height) = (f64::from(frame.size.width), f64::from(frame.size.height));
        // SAFETY: The views are retained and live on the main thread.
        unsafe {
            let gpui: CgRect = msg_send![&*self.gpui_view, frame];
            let superview: *mut AnyObject = msg_send![&*self.gpui_view, superview];
            if superview.is_null() {
                return;
            }
            let flipped: Bool = msg_send![superview, isFlipped];
            let top = if flipped.as_bool() {
                gpui.origin.y + y
            } else {
                gpui.origin.y + gpui.size.height - y - height
            };
            let next = CgRect {
                origin: CgPoint {
                    x: gpui.origin.x + x,
                    y: top,
                },
                size: CgSize { width, height },
            };
            if self.frame != Some(next) {
                self.frame = Some(next);
                let _: () = msg_send![&*self.container, setFrame: next];
            }
        }
    }

    fn set_visibility(&mut self, visibility: OverlayVisibility) {
        let shown = visibility == OverlayVisibility::Shown;
        self.state.shown.set(shown);
        if !shown {
            self.release_keyboard();
        }
        let alpha = if shown { 1.0f64 } else { 0.0f64 };
        // Never `setHidden`: WebKit then slows the page's timers and may suspend it, while
        // plugins still have messages to pass. The page itself slows its drawing down.
        // SAFETY: The container is retained and live on the main thread.
        unsafe {
            let _: () = msg_send![&*self.container, setAlphaValue: alpha];
        }
    }

    fn set_corner_radius(&mut self, radius_pt: f32) {
        debug_assert_main_thread("MacPluginOverlay::set_corner_radius");
        let mask = if radius_pt.is_finite() && radius_pt > 0.0 {
            crate::events::CornerMask::ALL
        } else {
            crate::events::CornerMask::NONE
        };
        // SAFETY: `self.container` is retained and live on the main thread.
        unsafe {
            inline_preview::sync_corner_clip(&self.container, &self.corner_clip, radius_pt, mask)
        };
    }

    fn set_regions(&mut self, regions: &[[f32; 4]]) {
        *self.state.regions.borrow_mut() = regions.to_vec();
    }

    fn holds_keyboard(&self) -> bool {
        // SAFETY: The container is retained and live on the main thread.
        unsafe { first_responder_in(&self.container) }.is_some()
    }

    fn take_keyboard(&mut self) {
        self.focus(&self.web_view);
    }

    fn release_keyboard(&mut self) {
        if self.holds_keyboard() {
            self.focus(&self.gpui_view);
        }
    }

    fn last_press(&self) -> Option<Instant> {
        self.state.last_press.get()
    }
}

impl Drop for MacPluginOverlay {
    fn drop(&mut self) {
        debug_assert_main_thread("MacPluginOverlay::drop");
        self.release_keyboard();
        // SAFETY: The views and the monitor are retained and live on the main thread. The
        // state is taken first, so a late hit test finds none and answers "nowhere".
        unsafe {
            if let Some(monitor) = self.key_monitor.take() {
                let _: () = msg_send![class!(NSEvent), removeMonitor: &*monitor];
            }
            take_layer_state(&self.container);
            let _: () = msg_send![&*self.web_view, removeFromSuperview];
            let _: () = msg_send![&*self.container, removeFromSuperview];
        }
    }
}

/// Creates a transparent web view and attaches it above GPUI's view.
pub(crate) fn new_plugin_overlay(
    config: &WebViewConfig,
    options: &WebViewInitOptions,
    host: BrowserHost,
    window: &Window,
) -> Result<PluginOverlayWebView, PluginOverlayError> {
    let backend = WkWebView::with_options(config, options, host);
    // SAFETY: `backend.view` is the live `WKWebView` just created on the main thread.
    unsafe { inline_preview::configure_transparent_appearance(&backend.view, false) };
    let layer = MacPluginOverlay::attach(backend.view.clone(), window)
        .map_err(PluginOverlayError::CreateFailed)?;
    Ok(PluginOverlayWebView {
        layer: Box::new(layer),
        backend: Box::new(backend),
    })
}
