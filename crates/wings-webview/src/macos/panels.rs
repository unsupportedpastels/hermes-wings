//! `WKUIDelegate` native modal panel callbacks (JS alert/confirm/prompt and file open panel).

use std::cell::Cell;
use std::ptr;

use block2::Block;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{class, msg_send};

use super::ffi::{CgPoint, CgRect, CgSize, guarded, ns_string, rust_string};
use crate::guards::real_web_view_denied;

const NS_ALERT_FIRST_BUTTON_RETURN: isize = 1000;
const NS_MODAL_RESPONSE_OK: isize = 1;
const PROMPT_INPUT_WIDTH: f64 = 260.0;
const PROMPT_INPUT_HEIGHT: f64 = 24.0;

fn can_present_panel(web_view: *mut AnyObject) -> bool {
    if real_web_view_denied() || web_view.is_null() {
        return false;
    }
    // SAFETY: `+[NSThread isMainThread]` is thread-safe, and `web_view` is non-null and live for this callback.
    unsafe {
        let is_main: Bool = msg_send![class!(NSThread), isMainThread];
        if !is_main.as_bool() {
            return false;
        }
        let window: *mut AnyObject = msg_send![web_view, window];
        !window.is_null()
    }
}

/// Builds a configured `NSAlert` with an `OK` button and an optional `Cancel` button.
///
/// # Safety
/// Caller must invoke on the AppKit main thread; `body` must be null or a live `NSString`.
// SAFETY: Caller must invoke on the AppKit main thread with `body` null or a live `NSString`.
unsafe fn build_alert(
    title: &str,
    body: *mut AnyObject,
    include_cancel: bool,
) -> Retained<AnyObject> {
    // SAFETY: `NSAlert` is allocated and configured on the main thread with valid `NSString` arguments.
    unsafe {
        let alert: Retained<AnyObject> = msg_send![class!(NSAlert), new];
        let _: () = msg_send![&*alert, setMessageText: &*ns_string(title)];
        let _: () = msg_send![&*alert, setInformativeText: &*ns_string(&rust_string(body))];
        let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: &*ns_string("OK")];
        if include_cancel {
            let _: *mut AnyObject = msg_send![&*alert, addButtonWithTitle: &*ns_string("Cancel")];
        }
        alert
    }
}

pub(super) extern "C" fn js_alert(
    _this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    message: *mut AnyObject,
    _frame: *mut AnyObject,
    handler: Option<&Block<dyn Fn()>>,
) {
    let Some(handler) = handler else {
        return;
    };
    guarded(|| {
        if !can_present_panel(web_view) {
            return;
        }
        // SAFETY: `can_present_panel` verified main-thread execution; `message` is null or a live `NSString`.
        unsafe {
            let alert = build_alert("Alert", message, false);
            let _: isize = msg_send![&*alert, runModal];
        }
    });
    handler.call(());
}

pub(super) extern "C" fn js_confirm(
    _this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    message: *mut AnyObject,
    _frame: *mut AnyObject,
    handler: Option<&Block<dyn Fn(Bool)>>,
) {
    let Some(handler) = handler else {
        return;
    };
    let answered = Cell::new(false);
    let answer = |ok: bool| {
        if !answered.replace(true) {
            handler.call((Bool::new(ok),));
        }
    };
    guarded(|| {
        if !can_present_panel(web_view) {
            return;
        }
        // SAFETY: `can_present_panel` verified main-thread execution; `message` is null or a live `NSString`.
        unsafe {
            let alert = build_alert("Confirm", message, true);
            let resp: isize = msg_send![&*alert, runModal];
            answer(resp == NS_ALERT_FIRST_BUTTON_RETURN);
        }
    });
    if !answered.get() {
        handler.call((Bool::NO,));
    }
}

pub(super) extern "C" fn js_prompt(
    _this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    prompt: *mut AnyObject,
    default_text: *mut AnyObject,
    _frame: *mut AnyObject,
    handler: Option<&Block<dyn Fn(*mut AnyObject)>>,
) {
    let Some(handler) = handler else {
        return;
    };
    let answered = Cell::new(false);
    let answer = |value: *mut AnyObject| {
        if !answered.replace(true) {
            handler.call((value,));
        }
    };
    guarded(|| {
        if !can_present_panel(web_view) {
            return;
        }
        // SAFETY: `can_present_panel` verified main-thread execution; `prompt` and `default_text` are null or live `NSString`s.
        unsafe {
            let alert = build_alert("Prompt", prompt, true);
            let input_frame = CgRect {
                origin: CgPoint::default(),
                size: CgSize {
                    width: PROMPT_INPUT_WIDTH,
                    height: PROMPT_INPUT_HEIGHT,
                },
            };
            let input: Allocated<AnyObject> = msg_send![class!(NSTextField), alloc];
            let input: Retained<AnyObject> = msg_send![input, initWithFrame: input_frame];
            if !default_text.is_null() {
                let initial = ns_string(&rust_string(default_text));
                let _: () = msg_send![&*input, setStringValue: &*initial];
            }
            let _: () = msg_send![&*alert, setAccessoryView: &*input];
            let _: () = msg_send![&*alert, layout];
            let alert_window: *mut AnyObject = msg_send![&*alert, window];
            if !alert_window.is_null() {
                let _: Bool = msg_send![alert_window, makeFirstResponder: &*input];
            }
            let resp: isize = msg_send![&*alert, runModal];
            if resp == NS_ALERT_FIRST_BUTTON_RETURN {
                let value: *mut AnyObject = msg_send![&*input, stringValue];
                if value.is_null() {
                    let empty = ns_string("");
                    answer(Retained::as_ptr(&empty) as *mut AnyObject);
                } else {
                    answer(value);
                }
            } else {
                answer(ptr::null_mut());
            }
        }
    });
    if !answered.get() {
        handler.call((ptr::null_mut(),));
    }
}

pub(super) extern "C" fn run_open_panel(
    _this: &AnyObject,
    _: Sel,
    web_view: *mut AnyObject,
    params: *mut AnyObject,
    _frame: *mut AnyObject,
    handler: Option<&Block<dyn Fn(*mut AnyObject)>>,
) {
    let Some(handler) = handler else {
        return;
    };
    let answered = Cell::new(false);
    let answer = |urls: *mut AnyObject| {
        if !answered.replace(true) {
            handler.call((urls,));
        }
    };
    guarded(|| {
        if !can_present_panel(web_view) || params.is_null() {
            return;
        }
        // SAFETY: `can_present_panel` verified main-thread execution; `params` is non-null and live `WKOpenPanelParameters`.
        unsafe {
            let multi: Bool = msg_send![params, allowsMultipleSelection];
            let dirs: Bool = msg_send![params, allowsDirectories];
            let panel: *mut AnyObject = msg_send![class!(NSOpenPanel), openPanel];
            if panel.is_null() {
                return;
            }
            let _: () = msg_send![panel, setCanChooseFiles: Bool::YES];
            let _: () = msg_send![panel, setCanChooseDirectories: dirs];
            let _: () = msg_send![panel, setAllowsMultipleSelection: multi];
            let resp: isize = msg_send![panel, runModal];
            if resp == NS_MODAL_RESPONSE_OK {
                let urls: *mut AnyObject = msg_send![panel, URLs];
                answer(urls);
            } else {
                answer(ptr::null_mut());
            }
        }
    });
    if !answered.get() {
        handler.call((ptr::null_mut(),));
    }
}
