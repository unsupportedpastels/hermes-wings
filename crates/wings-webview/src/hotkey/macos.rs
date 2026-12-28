//! Carbon `RegisterEventHotKey`, the system call that needs no accessibility permission.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;

use super::Shortcut;

type OsStatus = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

type EventHandler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> OsStatus;

#[link(name = "Carbon", kind = "framework")]
// SAFETY: Signatures copied from `CarbonEvents.h` and `CarbonEventsCore.h`.
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandler,
        count: usize,
        types: *const EventType,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> OsStatus;
    fn RemoveEventHandler(handler: *mut c_void) -> OsStatus;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> OsStatus;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> OsStatus;
}

const KEYBOARD_CLASS: u32 = u32::from_be_bytes(*b"keyb");
const HOTKEY_PRESSED: u32 = 5;
const SIGNATURE: u32 = u32::from_be_bytes(*b"HWqe");
const COMMAND: u32 = 0x0100;
const SHIFT: u32 = 0x0200;
const OPTION: u32 = 0x0800;
const CONTROL: u32 = 0x1000;

type Handler = Rc<dyn Fn()>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

extern "C" fn pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> OsStatus {
    let handler = HANDLER.with(|h| h.borrow().clone());
    if let Some(handler) = handler {
        handler();
    }
    0
}

fn flags(shortcut: &Shortcut) -> u32 {
    let mut flags = 0;
    for (name, flag) in [
        ("CommandOrControl", COMMAND),
        ("Command", COMMAND),
        ("Super", COMMAND),
        ("Control", CONTROL),
        ("Alt", OPTION),
        ("Shift", SHIFT),
    ] {
        if shortcut.has(name) {
            flags |= flag;
        }
    }
    flags
}

/// The registration, for as long as it is held.
pub struct Hotkey {
    hotkey: *mut c_void,
    handler: *mut c_void,
}

impl Hotkey {
    /// `None` when another app already has the shortcut.
    pub fn new(shortcut: &Shortcut, on_press: impl Fn() + 'static) -> Option<Self> {
        let mut held = Self {
            hotkey: null_mut(),
            handler: null_mut(),
        };
        let types = EventType {
            class: KEYBOARD_CLASS,
            kind: HOTKEY_PRESSED,
        };
        let id = HotKeyId {
            signature: SIGNATURE,
            id: 1,
        };
        // SAFETY: Main-thread Carbon calls with live out-pointers; `held` releases what succeeded.
        let ok = unsafe {
            let target = GetApplicationEventTarget();
            let data = null_mut();
            InstallEventHandler(target, pressed, 1, &types, data, &mut held.handler) == 0
                && RegisterEventHotKey(
                    shortcut.mac_code,
                    flags(shortcut),
                    id,
                    target,
                    0,
                    &mut held.hotkey,
                ) == 0
        };
        if !ok {
            return None;
        }
        HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(on_press)));
        Some(held)
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        // SAFETY: Releases only what this value registered, on the main thread.
        unsafe {
            if !self.hotkey.is_null() {
                HANDLER.with(|h| h.borrow_mut().take());
                let _ = UnregisterEventHotKey(self.hotkey);
            }
            if !self.handler.is_null() {
                let _ = RemoveEventHandler(self.handler);
            }
        }
    }
}
