//! Takes a closed page's view out of the window until it is shown again.
//!
//! WebKit keeps a hidden view's drawing surfaces as long as the view sits in a window, at the full
//! size it had. Outside a window it frees them. The page itself, its scroll position and what was
//! typed stay as they are.

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;

/// Holds GPUI's clipping container while the view is out of it.
#[derive(Default)]
pub(super) struct Parked(Option<Retained<AnyObject>>);

impl Parked {
    /// Does nothing for a view that was never attached to a window.
    pub(super) fn set(&mut self, view: &AnyObject, parked: bool) {
        // SAFETY: `view` is a live `WKWebView` and the container a live `NSView`, both used on the
        // main thread. The container is retained here for as long as the view is out of it.
        unsafe {
            if !parked {
                if let Some(container) = self.0.take() {
                    let _: () = msg_send![&*container, addSubview: view];
                }
            } else if self.0.is_none() {
                self.0 = msg_send![view, superview];
                if self.0.is_some() {
                    let _: () = msg_send![view, removeFromSuperview];
                }
            }
        }
    }
}
