//! Win32 notification-area icon on a hidden window of the UI thread.

use std::cell::RefCell;
use std::rc::Rc;

use ::windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, HMENU, IDI_APPLICATION, IsIconic, IsWindow, LoadIconW, MF_SEPARATOR, MF_STRING,
    RegisterClassW, RegisterWindowMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow,
    ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu, WINDOW_EX_STYLE, WM_APP, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use ::windows::core::{PCWSTR, w};

use super::{QUIT_LABEL, SHOW_LABEL, TOOLTIP, TrayChoice};

const TRAY_MESSAGE: u32 = WM_APP + 41;
const ICON_ID: u32 = 1;
const MENU_SHOW: usize = 1;
const MENU_QUIT: usize = 2;
/// `resources/windows/wings.rc` icon id.
const APP_ICON: usize = 1;

type Handler = Rc<dyn Fn(TrayChoice)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
    /// Explorer announces a new taskbar with this message; every icon must be added again.
    // SAFETY: Registers a system message by a constant, NUL-terminated name.
    static TASKBAR_CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn choose(choice: TrayChoice) {
    let handler = HANDLER.with(|h| h.borrow().clone());
    if let Some(handler) = handler {
        handler(choice);
    }
}

fn show_menu(hwnd: HWND) {
    let (show, quit) = (wide(SHOW_LABEL), wide(QUIT_LABEL));
    // SAFETY: Every string outlives the calls, the menu is destroyed here, and `hwnd` is the live
    // tray window on its own thread.
    let picked = unsafe {
        let Ok(menu): Result<HMENU, _> = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, MENU_SHOW, PCWSTR(show.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, PCWSTR(quit.as_ptr()));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu stays open when the person clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY;
        let picked = TrackPopupMenu(menu, flags, at.x, at.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        picked.0 as usize
    };
    match picked {
        MENU_SHOW => choose(TrayChoice::Show),
        MENU_QUIT => choose(TrayChoice::Quit),
        _ => {}
    }
}

// SAFETY: Only Windows calls this, with the live window and message arguments of its class.
unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == TRAY_MESSAGE {
        match lp.0 as u32 {
            WM_LBUTTONUP => choose(TrayChoice::Show),
            WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == TASKBAR_CREATED.with(|m| *m) {
        let _ = add_icon(hwnd);
    }
    // SAFETY: Default handling of the message this procedure was called with.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY_MESSAGE,
        ..Default::default()
    };
    for (slot, unit) in data.szTip.iter_mut().zip(wide(TOOLTIP)) {
        *slot = unit;
    }
    data
}

fn add_icon(hwnd: HWND) -> bool {
    let mut data = icon_data(hwnd);
    // SAFETY: Resource ids are passed as MAKEINTRESOURCE values and `data` is fully initialized.
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let own = LoadIconW(Some(HINSTANCE(module.0)), PCWSTR(APP_ICON as *const u16));
        let Ok(icon) = own.or_else(|_| LoadIconW(None, IDI_APPLICATION)) else {
            return false;
        };
        data.hIcon = icon;
        Shell_NotifyIconW(NIM_ADD, &data).as_bool()
    }
}

/// The icon, for as long as it is held.
pub struct Tray(HWND);

impl Tray {
    pub fn new(on_choice: impl Fn(TrayChoice) + 'static) -> Option<Self> {
        let class = w!("HermesWingsTray");
        // SAFETY: Registers and creates an invisible top-level window owned by this thread. A
        // message-only window would miss the taskbar's broadcast.
        let hwnd = unsafe {
            let module = GetModuleHandleW(None).ok()?;
            let definition = WNDCLASSW {
                lpfnWndProc: Some(tray_proc),
                hInstance: HINSTANCE(module.0),
                lpszClassName: class,
                ..Default::default()
            };
            // Zero also means "already registered", which is fine.
            let _ = RegisterClassW(&definition);
            let style = WINDOW_EX_STYLE(0);
            let (owner, menu) = (None, None);
            let module = Some(HINSTANCE(module.0));
            CreateWindowExW(
                style,
                class,
                class,
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                owner,
                menu,
                module,
                None,
            )
            .ok()?
        };
        let tray = Self(hwnd);
        if !add_icon(hwnd) {
            return None;
        }
        HANDLER.with(|h| *h.borrow_mut() = Some(Rc::new(on_choice)));
        Some(tray)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        HANDLER.with(|h| h.borrow_mut().take());
        // SAFETY: Removes this window's own icon, then the window, on the thread that made both.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0));
            let _ = DestroyWindow(self.0);
        }
    }
}

/// A window's `HWND`. Hiding one sends messages to it, so act only outside a GPUI update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeWindow(isize);

impl NativeWindow {
    pub fn of(window: &gpui::Window) -> Option<Self> {
        let hwnd = crate::windows::parent_window(window)?;
        Some(Self(hwnd.0 as isize))
    }

    fn live(self) -> Option<HWND> {
        let hwnd = HWND(self.0 as *mut core::ffi::c_void);
        // SAFETY: Only asks whether the handle still names a window.
        unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
    }

    pub fn is_minimized(self) -> bool {
        let Some(hwnd) = self.live() else {
            return false;
        };
        // SAFETY: `live` checked the handle.
        unsafe { IsIconic(hwnd) }.as_bool()
    }

    /// Hides the window and with it its taskbar button.
    pub fn hide(self) {
        if let Some(hwnd) = self.live() {
            // SAFETY: `live` checked the handle.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }

    pub fn show(self) {
        let minimized = self.is_minimized();
        if let Some(hwnd) = self.live() {
            // SAFETY: `live` checked the handle. A window that is only painted again takes no
            // input, so it is also brought to the front.
            unsafe {
                let _ = ShowWindow(hwnd, if minimized { SW_RESTORE } else { SW_SHOW });
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn hide_app_icon(_: bool) {}
}
