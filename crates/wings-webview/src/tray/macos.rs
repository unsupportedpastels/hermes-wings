//! AppKit menu bar item.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};

use super::{QUIT_LABEL, SHOW_LABEL, TOOLTIP, TrayChoice};
use crate::macos::{CgSize, ns_string as string};

const SQUARE_LENGTH: f64 = -2.0;
const ICON_SIDE: f64 = 18.0;
const POLICY_REGULAR: isize = 0;
const POLICY_ACCESSORY: isize = 1;

type Handler = Rc<dyn Fn(TrayChoice)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

fn choose(choice: TrayChoice) {
    let handler = HANDLER.with(|h| h.borrow().clone());
    if let Some(handler) = handler {
        handler(choice);
    }
}

extern "C" fn show_chosen(_: &AnyObject, _: Sel, _: *mut AnyObject) {
    choose(TrayChoice::Show);
}

extern "C" fn quit_chosen(_: &AnyObject, _: Sel, _: *mut AnyObject) {
    choose(TrayChoice::Quit);
}

fn target_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut b =
            ClassBuilder::new(c"WingsTrayTarget", class!(NSObject)).expect("registered once");
        // SAFETY: Both implementations match the `-(void)action:(id)sender` signature.
        unsafe {
            b.add_method(sel!(showHermes:), show_chosen as extern "C" fn(_, _, _));
            b.add_method(sel!(quitHermes:), quit_chosen as extern "C" fn(_, _, _));
        }
        b.register()
    })
}

/// The menu bar item, for as long as it is held.
pub struct Tray {
    item: Retained<AnyObject>,
    _target: Retained<AnyObject>,
}

impl Tray {
    pub fn new(on_choice: impl Fn(TrayChoice) + 'static) -> Option<Self> {
        // SAFETY: AppKit calls on the main thread with live objects; the item keeps its menu, and
        // this value keeps the target the menu items only point at.
        unsafe {
            let target: Option<Retained<AnyObject>> = msg_send![target_class(), new];
            let target = target?;
            let bar: *mut AnyObject = msg_send![class!(NSStatusBar), systemStatusBar];
            let item: Option<Retained<AnyObject>> =
                msg_send![bar, statusItemWithLength: SQUARE_LENGTH];
            let item = item?;
            let button: *mut AnyObject = msg_send![&*item, button];
            let named: *mut AnyObject =
                msg_send![class!(NSImage), imageNamed: &*string("NSApplicationIcon")];
            let image: Option<Retained<AnyObject>> = msg_send![named, copy];
            if let Some(image) = image {
                let side = CgSize {
                    width: ICON_SIDE,
                    height: ICON_SIDE,
                };
                let _: () = msg_send![&*image, setSize: side];
                let _: () = msg_send![button, setImage: &*image];
            } else {
                let _: () = msg_send![button, setTitle: &*string("H")];
            }
            let _: () = msg_send![button, setToolTip: &*string(TOOLTIP)];
            let menu: Option<Retained<AnyObject>> = msg_send![class!(NSMenu), new];
            let menu = menu?;
            let add = |label: &str, action: Sel| {
                let (title, no_key) = (string(label), string(""));
                let row: *mut AnyObject = msg_send![
                    &*menu, addItemWithTitle: &*title, action: action, keyEquivalent: &*no_key
                ];
                let _: () = msg_send![row, setTarget: &*target];
            };
            add(SHOW_LABEL, sel!(showHermes:));
            let line: *mut AnyObject = msg_send![class!(NSMenuItem), separatorItem];
            let _: () = msg_send![&*menu, addItem: line];
            add(QUIT_LABEL, sel!(quitHermes:));
            let _: () = msg_send![&*item, setMenu: &*menu];
            HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(on_choice)));
            Some(Self {
                item,
                _target: target,
            })
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        HANDLER.with(|h| h.borrow_mut().take());
        // SAFETY: Removes this value's own live item on the main thread.
        unsafe {
            let bar: *mut AnyObject = msg_send![class!(NSStatusBar), systemStatusBar];
            let _: () = msg_send![bar, removeStatusItem: &*self.item];
        }
    }
}

/// A window's number. Ordering one out calls its delegate, so act only outside a GPUI update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeWindow(isize);

fn app() -> *mut AnyObject {
    // SAFETY: The shared application object always exists once GPUI runs.
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

impl NativeWindow {
    pub fn of(window: &gpui::Window) -> Option<Self> {
        let view = crate::macos::gpui_view(window)?;
        // SAFETY: `view` is the window's live `NSView` on the main thread.
        let number: isize = unsafe {
            let win: *mut AnyObject = msg_send![view, window];
            msg_send![win, windowNumber]
        };
        (number > 0).then_some(Self(number))
    }

    /// The window itself, or null when it was closed since.
    fn live(self) -> *mut AnyObject {
        // SAFETY: AppKit looks the number up and answers nil for an unknown one.
        unsafe { msg_send![app(), windowWithWindowNumber: self.0] }
    }

    pub fn is_minimized(self) -> bool {
        // SAFETY: Messaging nil answers false.
        let minimized: Bool = unsafe { msg_send![self.live(), isMiniaturized] };
        minimized.as_bool()
    }

    pub fn hide(self) {
        let nil: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: Messaging nil does nothing.
        let _: () = unsafe { msg_send![self.live(), orderOut: nil] };
    }

    pub fn show(self) {
        let nil: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: Messaging nil does nothing.
        unsafe {
            let win = self.live();
            if self.is_minimized() {
                let _: () = msg_send![win, deminiaturize: nil];
            }
            let _: () = msg_send![win, makeKeyAndOrderFront: nil];
            let _: () = msg_send![app(), activateIgnoringOtherApps: Bool::YES];
        }
    }

    /// Takes the app out of the Dock while every window is behind the tray icon.
    pub fn hide_app_icon(hide: bool) {
        let policy = if hide {
            POLICY_ACCESSORY
        } else {
            POLICY_REGULAR
        };
        // SAFETY: A plain setting on the shared application object.
        let _: Bool = unsafe { msg_send![app(), setActivationPolicy: policy] };
    }
}
