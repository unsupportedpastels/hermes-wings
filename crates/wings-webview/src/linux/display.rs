//! Match the webview host to the mode selected at startup. Keep the desktop
//! environment intact: child processes can still choose native Wayland.

use std::ffi::OsStr;
use std::sync::OnceLock;

use super::ffi::load_api;

fn present(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

fn choose_xwayland(
    display: Option<&OsStr>,
    wayland: Option<&OsStr>,
    native: bool,
    headless: bool,
    probe: impl FnOnce() -> bool,
) -> bool {
    present(wayland) && present(display) && !native && !headless && probe()
}

// An inherited DISPLAY can be stale, or the server can refuse the connection.
// Try Xlib's real connection and authentication rather than testing a socket path.
fn xwayland_ready() -> bool {
    let Ok(api) = load_api() else {
        return false;
    };
    // SAFETY: NULL selects DISPLAY. We own and immediately close the temporary
    // connection, without sharing its pointer or touching GTK's display.
    unsafe {
        let display = (api.x_open_display)(std::ptr::null());
        if display.is_null() {
            return false;
        }
        (api.x_close_display)(display);
    }
    true
}

fn native_requested() -> bool {
    std::env::var_os("WINGS_NATIVE_WAYLAND").as_deref() == Some(OsStr::new("1"))
}

/// Whether Wings should use GPUI's X11 mode on a Wayland desktop. Only
/// select it when embedded pages can use it. Decide once for all windows.
pub fn prefer_xwayland() -> bool {
    static PREFER: OnceLock<bool> = OnceLock::new();
    *PREFER.get_or_init(|| {
        choose_xwayland(
            std::env::var_os("DISPLAY").as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").as_deref(),
            native_requested(),
            std::env::var_os("GPUI_HEADLESS").is_some(),
            xwayland_ready,
        )
    })
}

pub(crate) fn unavailable_message() -> &'static str {
    if !super::webkit_present() {
        "Install WebKitGTK 4.1 (libwebkit2gtk-4.1.so.0), then restart Wings."
    } else if native_requested() {
        "This page needs XWayland. Restart Wings without WINGS_NATIVE_WAYLAND=1."
    } else {
        "Wings can't connect to XWayland. Install or enable it, then restart Wings."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xwayland_needs_both_displays_a_runtime_and_a_working_connection() {
        let values = [None, Some(OsStr::new("")), Some(OsStr::new("set"))];
        for x in values {
            for wayland in values {
                for bits in 0..16 {
                    let native = bits & 1 != 0;
                    let headless = bits & 2 != 0;
                    let webkit = bits & 4 != 0;
                    let connected = bits & 8 != 0;
                    let eligible = x == values[2] && wayland == values[2] && !native && !headless;
                    let mut probed = false;
                    let chosen = choose_xwayland(x, wayland, native, headless, || {
                        probed = true;
                        webkit && connected
                    });
                    assert_eq!(probed, eligible);
                    assert_eq!(chosen, eligible && webkit && connected);
                }
            }
        }
    }
}
