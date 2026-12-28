//! Seconds since the user last touched this computer, where the OS has one
//! clock for it (macOS and Windows). Linux desktops do not share one, so the
//! page falls back to its own pointer and key clock, as Hermes Desktop does.

/// `None` when this OS has no system-wide idle clock.
pub fn seconds() -> Option<f64> {
    imp::seconds().filter(|s| s.is_finite() && *s >= 0.0)
}

#[cfg(target_os = "macos")]
mod imp {
    const COMBINED_SESSION: i32 = 0;
    const ANY_INPUT: u32 = u32::MAX;

    #[link(name = "ApplicationServices", kind = "framework")]
    // SAFETY: Matches `CGEventSource.h`; the function takes two plain integers and returns a double.
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
    }

    pub(super) fn seconds() -> Option<f64> {
        // SAFETY: Both arguments are documented constants; the call has no other preconditions.
        Some(unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION, ANY_INPUT) })
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    pub(super) fn seconds() -> Option<f64> {
        let mut info = LASTINPUTINFO {
            cbSize: u32::try_from(size_of::<LASTINPUTINFO>()).ok()?,
            dwTime: 0,
        };
        // SAFETY: `info` is a live, correctly sized `LASTINPUTINFO` for the call.
        if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
            return None;
        }
        // SAFETY: `GetTickCount` has no preconditions.
        let now = unsafe { GetTickCount() };
        // Both ticks wrap together every 49.7 days.
        Some(f64::from(now.wrapping_sub(info.dwTime)) / 1000.0)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub(super) fn seconds() -> Option<f64> {
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn linux_reports_no_system_clock() {
        assert_eq!(super::seconds(), None);
    }
}
