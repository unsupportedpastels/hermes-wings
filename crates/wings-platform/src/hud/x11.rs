//! X11: regular managed, undecorated window with EWMH stacking hints. The
//! passive grab has its own XCB connection; never drain GPUI's event queue.
use super::*;
use std::{
    ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void},
    io::PipeWriter,
    os::fd::AsRawFd,
    ptr, thread,
};

type Display = *mut c_void;
type Xid = c_ulong;
#[repr(C)]
struct Message {
    kind: c_int,
    serial: c_ulong,
    sent: c_int,
    display: Display,
    window: Xid,
    atom: Xid,
    format: c_int,
    data: [c_long; 5],
    padding: [c_long; 16],
}

#[link(name = "dl")]
// SAFETY: POSIX dlfcn.h declarations; no X11 link requirement on other desktops.
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

struct Library(*mut c_void);
impl Library {
    fn open(name: &CStr) -> Option<Self> {
        const RTLD_NOW: c_int = 2; // Local scope, fail before publishing a partial API.
        // SAFETY: name is NUL-terminated; a successful call owns one reference.
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        (!handle.is_null()).then(|| Self(handle))
    }
    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: live handle and a NUL-terminated name. Never call a null address.
        let ptr = unsafe { dlsym(self.0, name.as_ptr()) };
        (!ptr.is_null()).then_some(ptr)
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: only incomplete loads release their owned handles; no pointers escaped.
        unsafe { dlclose(self.0) };
    }
}

// Keep each ABI declaration next to its symbol name. No X connection or worker
// until Host::open, even when the menu needs to know whether to offer the action.
macro_rules! x_api {
    ($($lib:ident: $soname:literal { $($field:ident: $symbol:literal($($arg:ty),*) $(-> $ret:ty)?;)+ })+) => {
        struct Api {
            $($(
                // SAFETY: signatures match the Xlib, XCB and Shape headers below.
                $field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,
            )+)+
        }
        impl Api {
            fn load() -> Option<Self> {
                $(let $lib = Library::open($soname)?;)+
                let api = Self {
                    $($($field: {
                        // SAFETY: same C signature as the corresponding field.
                        type F = unsafe extern "C" fn($($arg),*) $(-> $ret)?;
                        let address = $lib.symbol($symbol)?;
                        // SAFETY: POSIX dlsym for this exact function, retained below.
                        unsafe { std::mem::transmute::<*mut c_void, F>(address) }
                    },)+)+
                };
                // The shared table lives until process exit, including on the grab thread.
                $(std::mem::forget($lib);)+
                Some(api)
            }
        }
    };
}

x_api! {
    x11: c"libX11.so.6" {
        open_display: c"XOpenDisplay"(*const c_char) -> Display;
        close_display: c"XCloseDisplay"(Display) -> c_int;
        default_root_window: c"XDefaultRootWindow"(Display) -> Xid;
        keysym_to_keycode: c"XKeysymToKeycode"(Display, Xid) -> u8;
        query_pointer: c"XQueryPointer"(Display, Xid, *mut Xid, *mut Xid, *mut c_int, *mut c_int, *mut c_int, *mut c_int, *mut u32) -> c_int;
        map_raised: c"XMapRaised"(Display, Xid) -> c_int;
        unmap_window: c"XUnmapWindow"(Display, Xid) -> c_int;
        move_resize_window: c"XMoveResizeWindow"(Display, Xid, c_int, c_int, u32, u32) -> c_int;
        intern_atom: c"XInternAtom"(Display, *const c_char, c_int) -> Xid;
        send_event: c"XSendEvent"(Display, Xid, c_int, c_long, *mut Message) -> c_int;
        change_property: c"XChangeProperty"(Display, Xid, Xid, Xid, c_int, c_int, *const u8, c_int) -> c_int;
        flush: c"XFlush"(Display) -> c_int;
    }
    xcb: c"libxcb.so.1" {
        xcb_connect: c"xcb_connect"(*const c_char, *mut c_int) -> Display;
        xcb_connection_has_error: c"xcb_connection_has_error"(Display) -> c_int;
        xcb_get_file_descriptor: c"xcb_get_file_descriptor"(Display) -> c_int;
        xcb_grab_key_checked: c"xcb_grab_key_checked"(Display, u8, u32, u16, u8, u8, u8) -> Cookie;
        xcb_request_check: c"xcb_request_check"(Display, Cookie) -> *mut c_void;
        xcb_poll_for_event: c"xcb_poll_for_event"(Display) -> *mut u8;
        xcb_disconnect: c"xcb_disconnect"(Display);
    }
    xext: c"libXext.so.6" {
        shape_query_extension: c"XShapeQueryExtension"(Display, *mut c_int, *mut c_int) -> c_int;
        shape_combine_rectangles: c"XShapeCombineRectangles"(Display, Xid, c_int, c_int, c_int, *mut Rectangle, c_int, c_int, c_int);
        shape_combine_mask: c"XShapeCombineMask"(Display, Xid, c_int, c_int, c_int, Xid, c_int);
    }
}

fn api() -> Option<&'static Api> {
    static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

pub(super) fn available() -> bool {
    api().is_some()
}

pub(super) struct Host {
    api: &'static Api,
    d: Display,
    root: Xid,
    listener: Option<(PipeWriter, thread::JoinHandle<()>)>,
}

impl Host {
    pub(super) fn open(owner: RawWindowHandle) -> Option<Self> {
        if !matches!(owner, RawWindowHandle::Xcb(_)) {
            return None;
        }
        let api = api()?;
        // SAFETY: null selects the same DISPLAY as the native window.
        unsafe {
            let d = (api.open_display)(ptr::null());
            (!d.is_null()).then(|| Self {
                api,
                d,
                root: (api.default_root_window)(d),
                listener: None,
            })
        }
    }
    pub(super) fn pointer(&self, scale: f32) -> Option<[f32; 2]> {
        let (mut root, mut child, mut x, mut y, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0, 0, 0);
        // SAFETY: each output is a separate local of the corresponding Xlib type.
        let ok = unsafe {
            (self.api.query_pointer)(
                self.d, self.root, &mut root, &mut child, &mut x, &mut y, &mut wx, &mut wy,
                &mut mask,
            )
        };
        (ok != 0).then_some([x as f32 / scale, y as f32 / scale])
    }
    pub(super) fn visibility(&self, window: RawWindowHandle, visible: bool) {
        let RawWindowHandle::Xcb(h) = window else {
            return;
        };
        // SAFETY: the borrowed handle is live until this request is flushed.
        unsafe {
            if visible {
                (self.api.map_raised)(self.d, h.window.get().into());
            } else {
                (self.api.unmap_window)(self.d, h.window.get().into());
            }
            (self.api.flush)(self.d);
        }
    }
    fn promote(&self, window: Xid) {
        let d = self.d;
        // SAFETY: NUL-terminated atom names. Format 32 in Xlib uses native longs.
        unsafe {
            let state = (self.api.intern_atom)(d, c"_NET_WM_STATE".as_ptr(), 0);
            let desktop = (self.api.intern_atom)(d, c"_NET_WM_DESKTOP".as_ptr(), 0);
            let hints = [
                c"_NET_WM_STATE_ABOVE",
                c"_NET_WM_STATE_STICKY",
                c"_NET_WM_STATE_SKIP_TASKBAR",
            ]
            .map(|n| (self.api.intern_atom)(d, n.as_ptr(), 0));
            let all = c_ulong::from(u32::MAX);
            (self.api.change_property)(d, window, state, 4, 32, 0, hints.as_ptr().cast(), 3);
            (self.api.change_property)(d, window, desktop, 6, 32, 0, (&raw const all).cast(), 1);
            for (atom, data) in [
                (state, [1, hints[0] as c_long, hints[1] as c_long, 1, 0]),
                (state, [1, hints[2] as c_long, 0, 1, 0]),
                (desktop, [-1, 1, 0, 0, 0]),
            ] {
                let mut event = Message {
                    kind: 33,
                    serial: 0,
                    sent: 1,
                    display: d,
                    window,
                    atom,
                    format: 32,
                    data,
                    padding: [0; 16],
                };
                (self.api.send_event)(d, self.root, 0, (1 << 19) | (1 << 20), &mut event);
            }
        }
    }
    pub(super) fn place(&self, window: RawWindowHandle, rect: Rect, scale: f32, initial: bool) {
        let RawWindowHandle::Xcb(h) = window else {
            return;
        };
        let w = h.window.get().into();
        if initial {
            self.promote(w);
        }
        let [x, y, width, height] = rect.map(|v| (v * scale).round() as i32);
        // SAFETY: live XID, positive dimensions; does not activate the window.
        unsafe {
            (self.api.move_resize_window)(
                self.d,
                w,
                x,
                y,
                width.max(1) as u32,
                height.max(1) as u32,
            );
            (self.api.flush)(self.d);
        }
    }
    pub(super) fn register(&mut self, fire: Fire) -> bool {
        if self.listener.is_some() {
            return false;
        }
        let Ok((read, write)) = std::io::pipe() else {
            return false;
        };
        // SAFETY: this UI-owned display is still open. XK_g is ASCII g.
        let key = unsafe { (self.api.keysym_to_keycode)(self.d, b'g'.into()) };
        if key == 0 {
            return false;
        }
        let api = self.api;
        let root = self.root as u32;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let Ok(worker) = thread::Builder::new()
            .name("hud-snap".into())
            .spawn(move || {
                let Some(conn) = Grab::new(api, root, key) else {
                    return;
                };
                let _ = tx.send(());
                conn.listen(read.as_raw_fd(), fire);
            })
        else {
            return false;
        };
        if rx.recv().is_err() {
            let _ = worker.join();
            return false;
        }
        self.listener = Some((write, worker));
        true
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if let Some((write, worker)) = self.listener.take() {
            drop(write);
            let _ = worker.join();
        }
        // SAFETY: unique owner, UI thread, no further uses.
        unsafe {
            (self.api.close_display)(self.d);
        }
    }
}
#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}
#[repr(C)]
struct Cookie {
    sequence: u32,
}
// SAFETY: POSIX declarations; poll borrows the live quit and connection descriptors.
unsafe extern "C" {
    fn free(p: *mut c_void);
    fn poll(fds: *mut PollFd, n: c_ulong, timeout: c_int) -> c_int;
}
struct Grab {
    api: &'static Api,
    d: Display,
}
impl Grab {
    fn new(api: &'static Api, root: u32, key: u8) -> Option<Self> {
        // SAFETY: private thread-owned connection, no shared event queue. Each
        // checked request returns either null or one caller-owned XCB error.
        unsafe {
            let d = (api.xcb_connect)(ptr::null(), ptr::null_mut());
            if d.is_null() {
                return None;
            }
            let conn = Self { api, d };
            if (api.xcb_connection_has_error)(d) != 0 {
                return None;
            }
            for lock in [0, 2, 16, 18] {
                let cookie = (api.xcb_grab_key_checked)(d, 0, root, 5 | lock, key, 1, 1);
                let err = (api.xcb_request_check)(d, cookie);
                if !err.is_null() {
                    free(err);
                    return None;
                }
            }
            Some(conn)
        }
    }
    fn listen(&self, quit: c_int, fire: Fire) {
        // SAFETY: both descriptors outlive poll. XCB events start with a
        // response type byte and must be freed by the caller exactly once.
        unsafe {
            let mut fds = [quit, (self.api.xcb_get_file_descriptor)(self.d)].map(|fd| PollFd {
                fd,
                events: 1,
                revents: 0,
            });
            loop {
                loop {
                    let ev = (self.api.xcb_poll_for_event)(self.d);
                    if ev.is_null() {
                        break;
                    }
                    let pressed = *ev == 2;
                    free(ev.cast());
                    if pressed {
                        fire();
                    }
                }
                if (self.api.xcb_connection_has_error)(self.d) != 0 {
                    return;
                }
                if poll(fds.as_mut_ptr(), 2, -1) < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if fds[0].revents != 0 || fds[1].revents != 1 {
                    return;
                }
            }
        }
    }
}
impl Drop for Grab {
    fn drop(&mut self) {
        // SAFETY: this worker owns the connection; closing releases all grabs.
        unsafe {
            (self.api.xcb_disconnect)(self.d);
        }
    }
}
#[repr(C)]
struct Rectangle {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

impl Host {
    pub(super) fn clip(&self, raw: RawWindowHandle, height: Option<u16>) {
        let RawWindowHandle::Xcb(h) = raw else { return };
        let w = h.window.get().into();
        let (mut event, mut err) = (0, 0);
        // SAFETY: valid target XID, live output locals. None restores the implicit
        // bounding region so future user resizes are not constrained to the old size.
        unsafe {
            if (self.api.shape_query_extension)(self.d, &mut event, &mut err) == 0 {
                return;
            }
            if let Some(height) = height {
                let mut r = Rectangle {
                    x: 0,
                    y: 0,
                    width: i16::MAX as u16,
                    height,
                };
                (self.api.shape_combine_rectangles)(self.d, w, 0, 0, 0, &mut r, 1, 0, 0);
            } else {
                (self.api.shape_combine_mask)(self.d, w, 0, 0, 0, 0, 0);
            }
            (self.api.flush)(self.d);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_missing_library_or_symbol_is_unavailable() {
        assert!(Library::open(c"libwings-hud-not-installed.so.0").is_none());
        // SAFETY: a null name asks for the main program, even without any X libraries.
        let handle = unsafe { dlopen(ptr::null(), 2) };
        assert!(!handle.is_null());
        assert!(
            Library(handle)
                .symbol(c"wings_hud_missing_symbol")
                .is_none()
        );
    }
}
