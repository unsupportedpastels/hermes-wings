//! `EnumWindows`, which lists top-level windows front to back.

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

use super::{Bounds, Listing, OpenWindow};

const MAX_TEXT: usize = 1_024;

pub(super) fn list(_: u32) -> Result<Listing, String> {
    let mut windows: Vec<OpenWindow> = Vec::new();
    let out = LPARAM(&raw mut windows as isize);
    // SAFETY: `add` only runs during this call, while `windows` is alive and otherwise unused.
    unsafe { EnumWindows(Some(add), out) }
        .map_err(|err| format!("Could not enumerate windows: {err}"))?;
    Ok(Listing {
        windows,
        ..Default::default()
    })
}

// SAFETY: C ABI of `WNDENUMPROC`; `out` is the `Vec` `list` passes for the length of the call.
unsafe extern "system" fn add(hwnd: HWND, out: LPARAM) -> BOOL {
    // SAFETY: See above; nothing else borrows the `Vec` while `EnumWindows` runs.
    let windows = unsafe { &mut *(out.0 as *mut Vec<OpenWindow>) };
    windows.extend(describe(hwnd));
    BOOL(1)
}

/// A window a person can see, or `None`.
fn describe(hwnd: HWND) -> Option<OpenWindow> {
    let (mut cloaked, mut rect, mut pid) = (0_u32, RECT::default(), 0_u32);
    let mut title = [0_u16; MAX_TEXT];
    // SAFETY: `hwnd` comes from `EnumWindows`; a window closed since then only makes these calls
    // fail. Every out pointer is a live local of the size given.
    let length = unsafe {
        let tool = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as isize != 0;
        if tool || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        // A store app the system hid still counts as visible.
        let size = size_of::<u32>() as u32;
        let state = (&raw mut cloaked).cast();
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, state, size);
        GetWindowRect(hwnd, &raw mut rect).ok()?;
        GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        GetWindowTextW(hwnd, &mut title)
    };
    if cloaked != 0 || pid == 0 {
        return None;
    }
    let length = usize::try_from(length).unwrap_or_default();
    Some(OpenWindow {
        app: app_name(pid).unwrap_or_default(),
        title: String::from_utf16_lossy(title.get(..length)?),
        id: hwnd.0 as usize as u64,
        pid,
        bounds: Bounds {
            x: rect.left.into(),
            y: rect.top.into(),
            width: (rect.right - rect.left).into(),
            height: (rect.bottom - rect.top).into(),
        },
    })
}

/// The program's file name without its extension.
fn app_name(pid: u32) -> Option<String> {
    let (mut path, mut length) = ([0_u16; MAX_TEXT], MAX_TEXT as u32);
    // SAFETY: The handle is closed once, and the buffer holds `length` units.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let buffer = PWSTR(path.as_mut_ptr());
        let named =
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer, &raw mut length);
        let _ = CloseHandle(process);
        named.ok()?;
    }
    let path = String::from_utf16_lossy(path.get(..length as usize)?);
    let file = std::path::Path::new(&path).file_stem()?;
    Some(file.to_string_lossy().into_owned())
}
