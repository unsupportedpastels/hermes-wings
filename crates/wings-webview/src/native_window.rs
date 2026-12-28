//! What the system can show behind a window, and the window's own opacity, which GPUI does not
//! offer (`apps/shared/src/translucency.ts`, `apps/desktop/electron/translucency.ts`).

use gpui::Window;

/// The first Windows 11 build with system backdrops, 22H2 (`WINDOWS_GLASS_MIN_BUILD`).
#[cfg(any(windows, test))]
const GLASS_MIN_BUILD: u32 = 22621;

/// The transparency this system can show. Linux has neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct WindowSupport {
    /// A system material behind see-through surfaces.
    pub glass: bool,
    /// Fading the whole window.
    pub fade: bool,
}

pub fn support() -> WindowSupport {
    WindowSupport {
        glass: platform::has_glass(),
        fade: cfg!(any(target_os = "macos", windows)),
    }
}

/// Whether the person asked the system for solid windows.
pub fn prefers_reduced_transparency() -> bool {
    platform::prefers_reduced_transparency()
}

/// What Windows 11 draws behind see-through surfaces (`DWM_SYSTEMBACKDROP_TYPE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Material {
    #[default]
    None = 1,
    Mica = 2,
    Acrylic = 3,
    Tabbed = 4,
}

/// Sets the material and whether it is drawn dark. GPUI has no acrylic of this kind: its blur is
/// an older call that leaves flat gray where Windows cannot blur, and it follows the system's
/// theme instead of the app's. Other systems ignore this.
pub fn set_material(window: &Window, material: Material, dark: bool) {
    #[cfg(windows)]
    platform::set_material(window, material, dark);
    #[cfg(not(windows))]
    let _ = (window, material, dark);
}

/// Has Windows 11 round the corners of a window without a title bar. Other systems ignore this.
pub fn round_corners(window: &Window) {
    #[cfg(windows)]
    platform::round_corners(window);
    #[cfg(not(windows))]
    let _ = window;
}

/// Takes the keyboard back from a page or preview inside `window`. A page there is a window of its
/// own on Windows and keeps the keyboard when the app around it is clicked. Other systems hand it
/// over themselves.
pub fn take_keyboard(window: &Window) {
    #[cfg(windows)]
    platform::take_keyboard(window);
    #[cfg(not(windows))]
    let _ = window;
}

#[cfg(windows)]
pub(crate) use platform::keyboard_from;

/// Fades the whole window, text included. `1.0` is solid.
pub fn set_opacity(window: &Window, opacity: f32) {
    platform::set_opacity(window, opacity.clamp(0.0, 1.0));
}

#[cfg(any(windows, test))]
fn build_has_glass(build: &str) -> bool {
    build
        .trim()
        .parse()
        .is_ok_and(|build: u32| build >= GLASS_MIN_BUILD)
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};

    pub(super) fn has_glass() -> bool {
        true
    }

    pub(super) fn prefers_reduced_transparency() -> bool {
        // SAFETY: Both selectors exist since macOS 10.10 and take no arguments; the shared
        // workspace lives for the whole process.
        unsafe {
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            let reduced: Bool = msg_send![workspace, accessibilityDisplayShouldReduceTransparency];
            reduced.as_bool()
        }
    }

    pub(super) fn set_opacity(window: &gpui::Window, opacity: f32) {
        let Some(view) = crate::macos::gpui_view(window) else {
            return;
        };
        // SAFETY: `view` is this window's live `NSView`, used on the main thread. Messages to a
        // nil window do nothing.
        unsafe {
            let native: *mut AnyObject = msg_send![view, window];
            let _: () = msg_send![native, setAlphaValue: f64::from(opacity)];
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::Material;
    use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS, HWND};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD,
        RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, IsChild, LWA_ALPHA, SetLayeredWindowAttributes,
        SetWindowLongPtrW, WS_EX_LAYERED,
    };
    use windows_core::{PCWSTR, w};

    /// Reads one registry value into `buffer` and returns how many bytes it filled.
    fn read(
        root: HKEY,
        key: PCWSTR,
        name: PCWSTR,
        kind: REG_ROUTINE_FLAGS,
        buffer: &mut [u16],
    ) -> Option<usize> {
        let mut bytes = u32::try_from(size_of_val(buffer)).ok()?;
        let data = buffer.as_mut_ptr().cast();
        // SAFETY: `key` and `name` are static NUL-terminated strings, and `bytes` is the exact
        // size of the writable `buffer`.
        let status = unsafe {
            let bytes = Some(&raw mut bytes);
            RegGetValueW(root, key, name, kind, None, Some(data), bytes)
        };
        (status == ERROR_SUCCESS).then_some(bytes as usize)
    }

    pub(super) fn has_glass() -> bool {
        static GLASS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *GLASS.get_or_init(|| {
            let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
            let mut text = [0_u16; 16];
            let name = w!("CurrentBuildNumber");
            let bytes = read(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ, &mut text);
            let units = bytes.map_or(0, |bytes| (bytes / 2).min(text.len()));
            let build = String::from_utf16_lossy(&text[..units]);
            super::build_has_glass(build.trim_end_matches('\0'))
        })
    }

    pub(super) fn prefers_reduced_transparency() -> bool {
        let key = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let mut value = [0_u16; 2];
        let name = w!("EnableTransparency");
        let read = read(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, &mut value);
        read == Some(4) && value == [0, 0]
    }

    fn hwnd(window: &gpui::Window) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut core::ffi::c_void)),
            _ => None,
        }
    }

    /// Gives `parent` the keyboard if `child`, or a window inside it, has it.
    pub(crate) fn keyboard_from(child: HWND, parent: HWND) {
        // SAFETY: both are windows of this thread; asking about a closed one answers no.
        unsafe {
            let focused = GetFocus();
            let inside = focused == child || IsChild(child, focused).as_bool();
            if inside && focused != parent && !focused.is_invalid() {
                let _ = SetFocus(Some(parent));
            }
        }
    }

    pub(super) fn take_keyboard(window: &gpui::Window) {
        if let Some(hwnd) = hwnd(window) {
            keyboard_from(hwnd, hwnd);
        }
    }

    pub(super) fn set_material(window: &gpui::Window, material: Material, dark: bool) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        for (name, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, i32::from(dark)),
            (DWMWA_SYSTEMBACKDROP_TYPE, material as i32),
        ] {
            // SAFETY: `hwnd` is this window's live handle, and both attributes take one 32-bit
            // value, which `value` is for the whole call. An older Windows refuses it.
            let _ = unsafe { DwmSetWindowAttribute(hwnd, name, (&raw const value).cast(), 4) };
        }
    }

    pub(super) fn round_corners(window: &gpui::Window) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let (name, value) = (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        // SAFETY: `hwnd` is this window's live handle, and the attribute takes one 32-bit value,
        // which `value` is for the whole call. An older Windows refuses it.
        let _ = unsafe { DwmSetWindowAttribute(hwnd, name, (&raw const value).cast(), 4) };
    }

    pub(super) fn set_opacity(window: &gpui::Window, opacity: f32) {
        let Some(hwnd) = hwnd(window) else {
            return;
        };
        let layered = WS_EX_LAYERED.0 as isize;
        // SAFETY: `hwnd` is this window's live handle, used on the thread that owns it.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            // A solid window leaves the layered path, which Windows draws no material behind.
            if opacity >= 1.0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style & !layered);
                return;
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | layered);
            let alpha = (opacity * 255.0).round() as u8;
            // A refused call leaves the window solid.
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub(super) fn has_glass() -> bool {
        false
    }

    pub(super) fn prefers_reduced_transparency() -> bool {
        false
    }

    pub(super) fn set_opacity(_window: &gpui::Window, _opacity: f32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_starts_with_windows_11_22h2() {
        for (build, glass) in [("22621", true), ("26100", true), ("22000", false)] {
            assert_eq!(build_has_glass(build), glass, "{build}");
        }
        assert!(!build_has_glass("") && !build_has_glass("unknown"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_offers_no_transparency() {
        assert_eq!(support(), WindowSupport::default());
    }
    /// The windows are never shown, so this needs no desktop.
    #[cfg(windows)]
    #[test]
    fn a_hidden_or_clicked_away_page_gives_the_keyboard_back() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_STYLE, WS_CHILD, WS_OVERLAPPED,
        };
        use windows_core::w;

        let open = |style: WINDOW_STYLE, parent| {
            // SAFETY: `STATIC` is a system class, and `parent` is none or a live window.
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!(""),
                    style,
                    0,
                    0,
                    9,
                    9,
                    parent,
                    None,
                    None,
                    None,
                )
            }
            .expect("window")
        };
        let app = open(WS_OVERLAPPED, None);
        let page = open(WS_CHILD, Some(app));
        let inner = open(WS_CHILD, Some(page));
        let other = open(WS_CHILD, Some(app));
        // SAFETY: all four windows are live and belong to this thread.
        let focus = |hwnd| unsafe {
            let _ = SetFocus(Some(hwnd));
            assert_eq!(GetFocus(), hwnd);
        };
        // SAFETY: reads this thread's own state.
        let focused = || unsafe { GetFocus() };

        for held in [page, inner] {
            focus(held);
            crate::windows::show_host(page, app, true);
            assert_eq!(focused(), held, "a page that stays keeps the keyboard");
            crate::windows::show_host(page, app, false);
            assert_eq!(focused(), app, "hidden");
            focus(held);
            keyboard_from(app, app);
            assert_eq!(focused(), app, "clicked away");
        }
        focus(other);
        crate::windows::show_host(page, app, false);
        assert_eq!(focused(), other, "another page keeps the keyboard");
        // SAFETY: `app` is live and takes its children with it.
        unsafe { DestroyWindow(app) }.expect("close");
    }
}
