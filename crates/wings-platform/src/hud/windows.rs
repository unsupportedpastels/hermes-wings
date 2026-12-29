//! Win32 tool window. Use a private message queue so GPUI's accelerator
//! translation cannot swallow WM_HOTKEY while a different app has focus.
use super::*;
use std::{sync::mpsc, thread};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
        },
        WindowsAndMessaging::*,
    },
};

pub(super) struct Host(Option<(u32, thread::JoinHandle<()>)>);
fn hwnd(raw: RawWindowHandle) -> Option<HWND> {
    let RawWindowHandle::Win32(h) = raw else {
        return None;
    };
    Some(HWND(h.hwnd.get() as *mut _))
}
impl Host {
    pub(super) fn open(owner: RawWindowHandle) -> Option<Self> {
        hwnd(owner)?;
        Some(Self(None))
    }
    pub(super) fn pointer(&self, scale: f32) -> Option<[f32; 2]> {
        let mut p = POINT::default();
        // SAFETY: p is writable for the duration of GetCursorPos.
        unsafe { GetCursorPos(&mut p) }.ok()?;
        Some([p.x as f32 / scale, p.y as f32 / scale])
    }
    pub(super) fn visibility(&self, raw: RawWindowHandle, visible: bool) {
        if let Some(w) = hwnd(raw) {
            // SAFETY: borrowed owner HWND, called from its UI thread.
            unsafe {
                let _ = ShowWindow(w, if visible { SW_SHOW } else { SW_HIDE });
            }
        }
    }
    pub(super) fn place(&self, raw: RawWindowHandle, rect: Rect, scale: f32, _: bool) {
        let Some(w) = hwnd(raw) else { return };
        let [x, y, width, height] = rect.map(|v| (v * scale).round() as i32);
        // SAFETY: current window only. Never activate on a global snap.
        unsafe {
            let _ = SetWindowPos(w, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE);
        }
    }
    pub(super) fn register(&mut self, fire: Fire) -> bool {
        if self.0.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let Ok(handle) = thread::Builder::new()
            .name("hud-snap".into())
            // SAFETY: this thread owns the queue and registration; hand off its ID only after setup.
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                if RegisterHotKey(None, 1, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, b'G'.into())
                    .is_err()
                {
                    return;
                }
                if tx.send(GetCurrentThreadId()).is_ok() {
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        if msg.message == WM_HOTKEY && msg.wParam.0 == 1 {
                            fire();
                        }
                    }
                }
                let _ = UnregisterHotKey(None, 1);
            })
        else {
            return false;
        };
        let Ok(id) = rx.recv() else {
            let _ = handle.join();
            return false;
        };
        self.0 = Some((id, handle));
        true
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if let Some((id, handle)) = self.0.take() {
            if !handle.is_finished() {
                // SAFETY: only signal the worker queue created for this registration.
                unsafe {
                    let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            let _ = handle.join();
        }
    }
}
#[link(name = "gdi32")]
// SAFETY: documented Win32 GDI region operations, with opaque HRGN handles.
unsafe extern "system" {
    fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> *mut std::ffi::c_void;
    fn DeleteObject(handle: *mut std::ffi::c_void) -> i32;
}
#[link(name = "user32")]
// SAFETY: SetWindowRgn takes ownership of the region on success.
unsafe extern "system" {
    fn SetWindowRgn(hwnd: *mut std::ffi::c_void, region: *mut std::ffi::c_void, redraw: i32)
    -> i32;
}
impl Host {
    pub(super) fn clip(&self, raw: RawWindowHandle, height: Option<u16>) {
        let Some(w) = hwnd(raw) else { return };
        // SAFETY: the borrowed HWND is on the UI thread. A null region restores
        // the whole window. Free a created region only if ownership did not transfer.
        unsafe {
            let region = height.map_or(std::ptr::null_mut(), |h| {
                CreateRectRgn(0, 0, 65535, h.into())
            });
            if SetWindowRgn(w.0, region, 1) == 0 && !region.is_null() {
                DeleteObject(region);
            }
        }
    }
}
