//! Runs [`EditCommand`]s on a `WKWebView` through the responder actions the
//! Edit menu uses, so `WebKit`'s own rules (password fields, read-only fields)
//! decide whether anything happens.

use objc2::runtime::{AnyObject, Bool};
use objc2::{msg_send, sel};

use crate::EditCommand;

pub(super) fn run(view: &AnyObject, command: EditCommand) -> Result<(), String> {
    let action = match command {
        EditCommand::Undo => {
            // SAFETY: `view` is a live `WKWebView` on the main thread; `undoManager` returns null or a live `NSUndoManager`.
            unsafe {
                let manager: *mut AnyObject = msg_send![view, undoManager];
                if !manager.is_null() {
                    let can: Bool = msg_send![manager, canUndo];
                    if can.as_bool() {
                        let _: () = msg_send![manager, undo];
                    }
                }
            }
            return Ok(());
        }
        EditCommand::Cut => sel!(cut:),
        EditCommand::Copy => sel!(copy:),
        EditCommand::Paste => sel!(paste:),
        EditCommand::SelectAll => sel!(selectAll:),
    };
    // SAFETY: `view` is a live `WKWebView` on the main thread; each action takes one nullable sender and is sent only when implemented.
    unsafe {
        let responds: Bool = msg_send![view, respondsToSelector: action];
        if !responds.as_bool() {
            return Err("editing command unavailable".into());
        }
        let _: *mut AnyObject =
            msg_send![view, performSelector: action, withObject: std::ptr::null_mut::<AnyObject>()];
    }
    Ok(())
}
