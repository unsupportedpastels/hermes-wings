//! NSPanel behavior and a single Carbon hot key. No event taps, accessibility
//! permission, screen recording, or private window-server interfaces.
use super::*;
use std::{
    cell::RefCell,
    ffi::{c_char, c_void},
    mem, ptr,
};
type Id = *mut c_void;
#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Frame {
    origin: Point,
    size: Point,
}
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
struct Pair(u32, u32);
const KEY: Pair = Pair(u32::from_be_bytes(*b"WHud"), 1);
const PRESSED: Pair = Pair(u32::from_be_bytes(*b"keyb"), 5);
thread_local! {static FIRE: RefCell<Option<Fire>> = const { RefCell::new(None) };}
#[link(name = "Carbon", kind = "framework")]
// SAFETY: public Carbon Event Manager ABI. The handler runs on the application thread.
unsafe extern "C" {
    fn GetApplicationEventTarget() -> Id;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: Pair,
        target: Id,
        flags: u32,
        out: *mut Id,
    ) -> i32;
    fn UnregisterEventHotKey(key: Id) -> i32;
    fn InstallEventHandler(
        target: Id,
        callback: extern "C" fn(Id, Id, Id) -> i32,
        n: u32,
        events: *const Pair,
        data: Id,
        out: *mut Id,
    ) -> i32;
    fn RemoveEventHandler(handler: Id) -> i32;
    fn GetEventParameter(
        event: Id,
        name: u32,
        kind: u32,
        actual: *mut u32,
        len: u32,
        size: *mut u32,
        out: Id,
    ) -> i32;
}
#[link(name = "CoreGraphics", kind = "framework")]
// SAFETY: public Quartz ABI on 64-bit macOS.
unsafe extern "C" {
    fn CGEventCreate(source: Id) -> Id;
    fn CGEventGetLocation(event: Id) -> Point;
    fn CGDisplayBounds(id: u32) -> Frame;
    fn CGMainDisplayID() -> u32;
    fn CFRelease(object: *const c_void);
}
#[link(name = "objc")]
// SAFETY: each call below casts the dispatch function to the selector's exact ABI.
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> Id;
}
extern "C" fn pressed(_: Id, event: Id, _: Id) -> i32 {
    let mut key = Pair::default();
    // SAFETY: Carbon provided a live event. EventHotKeyID is two UInt32 fields.
    let err = unsafe {
        GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            ptr::null_mut(),
            8,
            ptr::null_mut(),
            (&raw mut key).cast(),
        )
    };
    if err != 0 || key != KEY {
        return -9874;
    }
    let _ = std::panic::catch_unwind(|| {
        FIRE.with_borrow(|f| {
            if let Some(f) = f {
                f()
            }
        })
    });
    0
}
fn panel(raw: RawWindowHandle) -> Option<Id> {
    let RawWindowHandle::AppKit(h) = raw else {
        return None;
    };
    // SAFETY: the NSView comes from a live UI-thread WindowHandle; -window returns NSWindow*.
    let win = unsafe {
        let get: extern "C" fn(Id, Id) -> Id = mem::transmute(objc_msgSend as *const ());
        get(h.ns_view.as_ptr(), sel_registerName(c"window".as_ptr()))
    };
    (!win.is_null()).then_some(win)
}
pub(super) fn global_area(display: u64, mut rect: Rect) -> Rect {
    // SAFETY: GPUI uses the CGDirectDisplayID as its display ID.
    let origin = unsafe { CGDisplayBounds(display as u32) }.origin;
    rect[0] += origin.x as f32;
    rect[1] += origin.y as f32;
    rect
}
pub(super) struct Host {
    handler: Id,
    key: Id,
}
impl Host {
    pub(super) fn open(owner: RawWindowHandle) -> Option<Self> {
        panel(owner)?;
        Some(Self {
            handler: ptr::null_mut(),
            key: ptr::null_mut(),
        })
    }
    pub(super) fn pointer(&self, _: f32) -> Option<[f32; 2]> {
        // SAFETY: null source creates a snapshot, not a posted event. Release the owned snapshot once.
        unsafe {
            let event = CGEventCreate(ptr::null_mut());
            if event.is_null() {
                return None;
            }
            let p = CGEventGetLocation(event);
            CFRelease(event);
            Some([p.x as f32, p.y as f32])
        }
    }
    pub(super) fn visibility(&self, raw: RawWindowHandle, show: bool) {
        let Some(w) = panel(raw) else { return };
        // SAFETY: orderOut: and makeKeyAndOrderFront: take one nullable sender.
        unsafe {
            let signal: extern "C" fn(Id, Id, Id) = mem::transmute(objc_msgSend as *const ());
            let action = if show {
                c"makeKeyAndOrderFront:"
            } else {
                c"orderOut:"
            };
            signal(w, sel_registerName(action.as_ptr()), ptr::null_mut());
        }
    }
    pub(super) fn place(&self, raw: RawWindowHandle, rect: Rect, _: f32, initial: bool) {
        let Some(w) = panel(raw) else { return };
        let [x, y, width, height] = rect.map(f64::from);
        // SAFETY: NSPanel is GPUI's live floating root. NSUInteger setters use
        // pointer-sized arguments. NSRect is passed by value, BOOL is one byte.
        unsafe {
            if initial {
                let set: extern "C" fn(Id, Id, usize) = mem::transmute(objc_msgSend as *const ());
                set(w, sel_registerName(c"setStyleMask:".as_ptr()), 0);
                // CanJoinAllSpaces | Stationary | IgnoresCycle | FullScreenAuxiliary.
                set(
                    w,
                    sel_registerName(c"setCollectionBehavior:".as_ptr()),
                    1 | 16 | 64 | 256,
                );
                let flag: extern "C" fn(Id, Id, u8) = mem::transmute(objc_msgSend as *const ());
                flag(w, sel_registerName(c"setHidesOnDeactivate:".as_ptr()), 0);
                flag(w, sel_registerName(c"setHasShadow:".as_ptr()), 0);
            }
            let top = CGDisplayBounds(CGMainDisplayID()).size.y;
            let frame = Frame {
                origin: Point {
                    x,
                    y: top - y - height,
                },
                size: Point {
                    x: width,
                    y: height,
                },
            };
            let set: extern "C" fn(Id, Id, Frame, u8) = mem::transmute(objc_msgSend as *const ());
            set(w, sel_registerName(c"setFrame:display:".as_ptr()), frame, 1);
        }
    }
    pub(super) fn register(&mut self, fire: Fire) -> bool {
        if !self.handler.is_null() || FIRE.with_borrow(Option::is_some) {
            return false;
        }
        // SAFETY: Carbon copies the event type and stores a static callback;
        // no Rust data pointers escape. kVK_ANSI_G, cmdKey | shiftKey.
        unsafe {
            let target = GetApplicationEventTarget();
            if InstallEventHandler(
                target,
                pressed,
                1,
                &PRESSED,
                ptr::null_mut(),
                &mut self.handler,
            ) != 0
            {
                return false;
            }
            if RegisterEventHotKey(5, 256 | 512, KEY, target, 0, &mut self.key) != 0 {
                RemoveEventHandler(self.handler);
                self.handler = ptr::null_mut();
                return false;
            }
        }
        FIRE.set(Some(fire));
        true
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if !self.handler.is_null() {
            FIRE.set(None);
            // SAFETY: the two successful registrations belong to this UI-thread host.
            unsafe {
                UnregisterEventHotKey(self.key);
                RemoveEventHandler(self.handler);
            }
        }
    }
}
