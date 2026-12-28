//! `RegisterHotKey` on a hidden window of the UI thread.

use std::cell::RefCell;
use std::rc::Rc;

use ::windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE,
    WM_HOTKEY, WNDCLASSW, WS_OVERLAPPED,
};
use ::windows::core::w;

use super::Shortcut;

const HOTKEY_ID: i32 = 1;

type Handler = Rc<dyn Fn()>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

// SAFETY: Only Windows calls this, with the live window and message arguments of its class.
unsafe extern "system" fn hotkey_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY {
        let handler = HANDLER.with(|h| h.borrow().clone());
        if let Some(handler) = handler {
            handler();
        }
        return LRESULT(0);
    }
    // SAFETY: Default handling of the message this procedure was called with.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn flags(shortcut: &Shortcut) -> HOT_KEY_MODIFIERS {
    let mut flags = MOD_NOREPEAT;
    for (names, flag) in [
        (&["CommandOrControl", "Control"][..], MOD_CONTROL),
        (&["Alt"][..], MOD_ALT),
        (&["Shift"][..], MOD_SHIFT),
        (&["Super", "Command"][..], MOD_WIN),
    ] {
        if names.iter().any(|n| shortcut.has(n)) {
            flags |= flag;
        }
    }
    flags
}

/// The registration, for as long as it is held.
pub struct Hotkey(HWND);

impl Hotkey {
    /// `None` when another app already has the shortcut.
    pub fn new(shortcut: &Shortcut, on_press: impl Fn() + 'static) -> Option<Self> {
        let class = w!("HermesWingsHotkey");
        // SAFETY: Registers and creates a message-only window owned by this thread.
        let hwnd = unsafe {
            let module = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            let definition = WNDCLASSW {
                lpfnWndProc: Some(hotkey_proc),
                hInstance: module,
                lpszClassName: class,
                ..Default::default()
            };
            // Zero also means "already registered", which is fine.
            let _ = RegisterClassW(&definition);
            let (style, parent) = (WINDOW_EX_STYLE(0), Some(HWND_MESSAGE));
            CreateWindowExW(
                style,
                class,
                class,
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                parent,
                None,
                Some(module),
                None,
            )
            .ok()?
        };
        let held = Self(hwnd);
        // SAFETY: `hwnd` is the live window created above, on its own thread.
        unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, flags(shortcut), shortcut.virtual_key) }
            .ok()?;
        HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(on_press)));
        Some(held)
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        HANDLER.with(|h| h.borrow_mut().take());
        // SAFETY: Releases this value's own registration and window on the thread that made them.
        unsafe {
            let _ = UnregisterHotKey(Some(self.0), HOTKEY_ID);
            let _ = DestroyWindow(self.0);
        }
    }
}
