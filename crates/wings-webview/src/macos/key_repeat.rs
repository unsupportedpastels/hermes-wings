//! What AppKit says of the key event it is delivering.
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};

const NS_EVENT_KEY_DOWN: usize = 10;

/// Whether AppKit is delivering the repeat of a key that is held down.
pub(crate) fn is_key_repeating() -> bool {
    // SAFETY: `+[NSThread isMainThread]` is a thread-safe Foundation class getter.
    let is_main: Bool = unsafe { msg_send![class!(NSThread), isMainThread] };
    if !is_main.as_bool() {
        return false;
    }
    // SAFETY: On the main thread the shared application and its current event, when there is one,
    // are live for this call. `isARepeat` is only sent to a key event, as AppKit requires.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut AnyObject = msg_send![app, currentEvent];
        if event.is_null() {
            return false;
        }
        let kind: usize = msg_send![event, type];
        if kind != NS_EVENT_KEY_DOWN {
            return false;
        }
        let repeats: Bool = msg_send![event, isARepeat];
        repeats.as_bool()
    }
}
