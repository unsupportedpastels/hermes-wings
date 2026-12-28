//! Whether the computer runs on its battery.

/// Whether the computer runs on its battery. `false` when that is not known.
pub fn on_battery() -> bool {
    imp::on_battery()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void};

    type Ref = *const c_void;

    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    // SAFETY: Declarations match `CFString.h` and `CFBase.h`.
    unsafe extern "C" {
        fn CFStringCreateWithCString(alloc: Ref, text: *const c_char, encoding: u32) -> Ref;
        fn CFEqual(a: Ref, b: Ref) -> u8;
        fn CFRelease(cf: Ref);
    }

    #[link(name = "IOKit", kind = "framework")]
    // SAFETY: Declarations match `IOPowerSources.h`.
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> Ref;
        fn IOPSGetProvidingPowerSourceType(snapshot: Ref) -> Ref;
    }

    /// An owned CoreFoundation object.
    struct Owned(Ref);

    impl Owned {
        fn new(cf: Ref) -> Option<Self> {
            (!cf.is_null()).then_some(Self(cf))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: Not null, and this value holds the one reference it was created with.
            unsafe { CFRelease(self.0) }
        }
    }

    pub(super) fn on_battery() -> bool {
        let name = c"Battery Power".as_ptr();
        // SAFETY: `name` ends in NUL and is copied; a null allocator means the default one.
        let battery = unsafe { CFStringCreateWithCString(std::ptr::null(), name, UTF8) };
        // SAFETY: The call has no preconditions and returns an object that is ours, or null.
        let sources = unsafe { IOPSCopyPowerSourcesInfo() };
        let (Some(battery), Some(sources)) = (Owned::new(battery), Owned::new(sources)) else {
            return false;
        };
        // SAFETY: Both objects are alive for the calls, and the returned text belongs to `sources`.
        unsafe {
            let kind = IOPSGetProvidingPowerSourceType(sources.0);
            !kind.is_null() && CFEqual(kind, battery.0) != 0
        }
    }
}

#[cfg(windows)]
mod imp {
    /// `SYSTEM_POWER_STATUS`.
    #[repr(C)]
    #[derive(Default)]
    struct PowerStatus {
        mains: u8,
        battery: u8,
        percent: u8,
        saver: u8,
        seconds_left: u32,
        seconds_full: u32,
    }

    #[link(name = "kernel32")]
    // SAFETY: The declaration matches `winbase.h`.
    unsafe extern "system" {
        fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
    }

    pub(super) fn on_battery() -> bool {
        let mut status = PowerStatus::default();
        // SAFETY: `status` is a live value of the documented layout.
        let known = unsafe { GetSystemPowerStatus(&mut status) } != 0;
        known && status.mains == 0
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use std::path::Path;

    pub(super) fn on_battery() -> bool {
        discharging(Path::new("/sys/class/power_supply"))
    }

    /// A battery is there and no mains supply is connected.
    fn discharging(dir: &Path) -> bool {
        let Ok(supplies) = std::fs::read_dir(dir) else {
            return false;
        };
        let (mut battery, mut mains) = (false, false);
        for supply in supplies.flatten() {
            let read = |name: &str| std::fs::read_to_string(supply.path().join(name));
            let is = |name: &str, want: &str| read(name).is_ok_and(|v| v.trim() == want);
            // The battery of a mouse or keyboard says nothing about the computer.
            battery |= is("type", "Battery") && !is("scope", "Device");
            mains |= !is("type", "Battery") && is("online", "1");
        }
        battery && !mains
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_laptop_without_its_charger_runs_on_battery() {
            let dir = std::env::temp_dir().join(format!("wings-power-{}", uuid::Uuid::new_v4()));
            let supply = |name: &str, files: &[(&str, &str)]| {
                std::fs::create_dir_all(dir.join(name)).unwrap();
                for (file, text) in files {
                    std::fs::write(dir.join(name).join(file), text).unwrap();
                }
            };
            assert!(!discharging(&dir), "no such folder");
            supply("mouse", &[("type", "Battery\n"), ("scope", "Device\n")]);
            assert!(!discharging(&dir), "a desktop with a wireless mouse");
            supply("BAT0", &[("type", "Battery\n")]);
            assert!(discharging(&dir));
            supply("AC", &[("type", "Mains\n"), ("online", "1\n")]);
            assert!(!discharging(&dir));
            supply("AC", &[("online", "0\n")]);
            assert!(discharging(&dir));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
