//! X11: regular managed, undecorated window with EWMH stacking hints. The
//! passive grab has its own XCB connection; never drain GPUI's event queue.
use super::*;
use std::{
    ffi::{c_char, c_int, c_long, c_ulong, c_void},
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

#[link(name = "X11")]
// SAFETY: Xlib ABI. This display is owned and used only by the UI thread.
unsafe extern "C" {
    fn XOpenDisplay(name: *const c_char) -> Display;
    fn XCloseDisplay(d: Display) -> c_int;
    fn XDefaultRootWindow(d: Display) -> Xid;
    fn XKeysymToKeycode(d: Display, symbol: Xid) -> u8;
    fn XQueryPointer(
        d: Display,
        w: Xid,
        root: *mut Xid,
        child: *mut Xid,
        x: *mut c_int,
        y: *mut c_int,
        wx: *mut c_int,
        wy: *mut c_int,
        mask: *mut u32,
    ) -> c_int;
    fn XMapRaised(d: Display, w: Xid) -> c_int;
    fn XUnmapWindow(d: Display, w: Xid) -> c_int;
    fn XMoveResizeWindow(d: Display, w: Xid, x: c_int, y: c_int, width: u32, height: u32) -> c_int;
    fn XInternAtom(d: Display, name: *const c_char, only: c_int) -> Xid;
    fn XSendEvent(d: Display, w: Xid, prop: c_int, mask: c_long, msg: *mut Message) -> c_int;
    fn XChangeProperty(
        d: Display,
        w: Xid,
        prop: Xid,
        kind: Xid,
        format: c_int,
        mode: c_int,
        data: *const u8,
        count: c_int,
    ) -> c_int;
    fn XFlush(d: Display) -> c_int;
}

pub(super) struct Host {
    d: Display,
    root: Xid,
    listener: Option<(PipeWriter, thread::JoinHandle<()>)>,
}

impl Host {
    pub(super) fn open(owner: RawWindowHandle) -> Option<Self> {
        if !matches!(owner, RawWindowHandle::Xcb(_)) {
            return None;
        }
        // SAFETY: null selects the same DISPLAY as the native window.
        unsafe {
            let d = XOpenDisplay(ptr::null());
            (!d.is_null()).then(|| Self {
                d,
                root: XDefaultRootWindow(d),
                listener: None,
            })
        }
    }
    pub(super) fn pointer(&self, scale: f32) -> Option<[f32; 2]> {
        let (mut root, mut child, mut x, mut y, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0, 0, 0);
        // SAFETY: each output is a separate local of the corresponding Xlib type.
        let ok = unsafe {
            XQueryPointer(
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
                XMapRaised(self.d, h.window.get().into());
            } else {
                XUnmapWindow(self.d, h.window.get().into());
            }
            XFlush(self.d);
        }
    }
    fn promote(&self, window: Xid) {
        let d = self.d;
        // SAFETY: NUL-terminated atom names. Format 32 in Xlib uses native longs.
        unsafe {
            let state = XInternAtom(d, c"_NET_WM_STATE".as_ptr(), 0);
            let desktop = XInternAtom(d, c"_NET_WM_DESKTOP".as_ptr(), 0);
            let hints = [
                c"_NET_WM_STATE_ABOVE",
                c"_NET_WM_STATE_STICKY",
                c"_NET_WM_STATE_SKIP_TASKBAR",
            ]
            .map(|n| XInternAtom(d, n.as_ptr(), 0));
            let all = c_ulong::from(u32::MAX);
            XChangeProperty(d, window, state, 4, 32, 0, hints.as_ptr().cast(), 3);
            XChangeProperty(d, window, desktop, 6, 32, 0, (&raw const all).cast(), 1);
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
                XSendEvent(d, self.root, 0, (1 << 19) | (1 << 20), &mut event);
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
            XMoveResizeWindow(self.d, w, x, y, width.max(1) as u32, height.max(1) as u32);
            XFlush(self.d);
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
        let key = unsafe { XKeysymToKeycode(self.d, b'g'.into()) };
        if key == 0 {
            return false;
        }
        let root = self.root as u32;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let Ok(worker) = thread::Builder::new()
            .name("hud-snap".into())
            .spawn(move || {
                let Some(conn) = Grab::new(root, key) else {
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
            XCloseDisplay(self.d);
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
#[link(name = "xcb")]
// SAFETY: libxcb and POSIX declarations; checked grabs do not install a global error handler.
unsafe extern "C" {
    fn xcb_connect(name: *const c_char, screen: *mut c_int) -> Display;
    fn xcb_connection_has_error(d: Display) -> c_int;
    fn xcb_get_file_descriptor(d: Display) -> c_int;
    fn xcb_grab_key_checked(
        d: Display,
        owner: u8,
        root: u32,
        mods: u16,
        key: u8,
        pointer: u8,
        keyboard: u8,
    ) -> Cookie;
    fn xcb_request_check(d: Display, cookie: Cookie) -> *mut c_void;
    fn xcb_poll_for_event(d: Display) -> *mut u8;
    fn xcb_disconnect(d: Display);
    fn free(p: *mut c_void);
    fn poll(fds: *mut PollFd, n: c_ulong, timeout: c_int) -> c_int;
}
struct Grab(Display);
impl Grab {
    fn new(root: u32, key: u8) -> Option<Self> {
        // SAFETY: private thread-owned connection, no shared event queue. Each
        // checked request returns either null or one caller-owned XCB error.
        unsafe {
            let d = xcb_connect(ptr::null(), ptr::null_mut());
            if d.is_null() {
                return None;
            }
            let conn = Self(d);
            if xcb_connection_has_error(d) != 0 {
                return None;
            }
            for lock in [0, 2, 16, 18] {
                let cookie = xcb_grab_key_checked(d, 0, root, 5 | lock, key, 1, 1);
                let err = xcb_request_check(d, cookie);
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
            let mut fds = [quit, xcb_get_file_descriptor(self.0)].map(|fd| PollFd {
                fd,
                events: 1,
                revents: 0,
            });
            loop {
                loop {
                    let ev = xcb_poll_for_event(self.0);
                    if ev.is_null() {
                        break;
                    }
                    let pressed = *ev == 2;
                    free(ev.cast());
                    if pressed {
                        fire();
                    }
                }
                if xcb_connection_has_error(self.0) != 0 {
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
            xcb_disconnect(self.0);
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
#[link(name = "Xext")]
// SAFETY: X Shape extension ABI. The server copies the short-lived rectangle.
unsafe extern "C" {
    fn XShapeQueryExtension(d: Display, event: *mut c_int, error: *mut c_int) -> c_int;
    fn XShapeCombineRectangles(
        d: Display,
        w: Xid,
        kind: c_int,
        x: c_int,
        y: c_int,
        rect: *mut Rectangle,
        count: c_int,
        op: c_int,
        ordering: c_int,
    );
    fn XShapeCombineMask(d: Display, w: Xid, kind: c_int, x: c_int, y: c_int, mask: Xid, op: c_int);
}
impl Host {
    pub(super) fn clip(&self, raw: RawWindowHandle, height: Option<u16>) {
        let RawWindowHandle::Xcb(h) = raw else { return };
        let w = h.window.get().into();
        let (mut event, mut err) = (0, 0);
        // SAFETY: valid target XID, live output locals. None restores the implicit
        // bounding region so future user resizes are not constrained to the old size.
        unsafe {
            if XShapeQueryExtension(self.d, &mut event, &mut err) == 0 {
                return;
            }
            if let Some(height) = height {
                let mut r = Rectangle {
                    x: 0,
                    y: 0,
                    width: i16::MAX as u16,
                    height,
                };
                XShapeCombineRectangles(self.d, w, 0, 0, 0, &mut r, 1, 0, 0);
            } else {
                XShapeCombineMask(self.d, w, 0, 0, 0, 0, 0);
            }
            XFlush(self.d);
        }
    }
}
