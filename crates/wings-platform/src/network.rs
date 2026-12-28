//! Tells when this computer's network changes: another Wi-Fi, a cable, a VPN.
//!
//! The system says so by itself, so the thread that waits for it sleeps all the time.

/// Calls `changed` after every change, from a thread of its own, until it returns `false`.
pub fn watch(changed: impl Fn() -> bool + Send + 'static) {
    let run = move || {
        let Some(mut source) = imp::Source::open() else {
            return;
        };
        while source.wait() && changed() {}
    };
    let thread = std::thread::Builder::new().name("wings-network".into());
    drop(thread.spawn(run));
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_int};
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::FromRawFd;

    // SAFETY: Matches `notify.h`, part of the system library every program links.
    unsafe extern "C" {
        fn notify_register_file_descriptor(
            name: *const c_char,
            fd: *mut c_int,
            flags: c_int,
            token: *mut c_int,
        ) -> u32;
    }

    pub(super) struct Source(File);

    impl Source {
        pub(super) fn open() -> Option<Self> {
            let name = c"com.apple.system.config.network_change";
            let (mut fd, mut token) = (-1, 0);
            let name = name.as_ptr();
            // SAFETY: The name ends in zero, and both pointers are to live integers.
            let status = unsafe { notify_register_file_descriptor(name, &mut fd, 0, &mut token) };
            if status != 0 || fd < 0 {
                return None;
            }
            // SAFETY: The call succeeded, so `fd` is open and nobody else closes it.
            Some(Self(unsafe { File::from_raw_fd(fd) }))
        }

        pub(super) fn wait(&mut self) -> bool {
            self.0.read_exact(&mut [0; 4]).is_ok()
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[link(name = "iphlpapi")]
    // SAFETY: Matches `iphlpapi.h`. With two null pointers the call waits for the next change.
    unsafe extern "system" {
        fn NotifyAddrChange(handle: *mut *mut c_void, overlapped: *mut c_void) -> u32;
    }

    pub(super) struct Source;

    impl Source {
        pub(super) fn open() -> Option<Self> {
            Some(Self)
        }

        pub(super) fn wait(&mut self) -> bool {
            // SAFETY: Null for both is the documented way to wait in the call.
            unsafe { NotifyAddrChange(null_mut(), null_mut()) == 0 }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{c_int, c_void};
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};

    const AF_NETLINK: u16 = 16;
    const SOCK_RAW_CLOEXEC: c_int = 3 | 0o2_000_000;
    const NETLINK_ROUTE: c_int = 0;
    /// Addresses and routes, of both versions of the protocol.
    const GROUPS: u32 = 0x10 | 0x40 | 0x100 | 0x400;

    #[repr(C)]
    struct Address {
        family: u16,
        pad: u16,
        pid: u32,
        groups: u32,
    }

    // SAFETY: Matches the C library every program links; `Address` is `sockaddr_nl`.
    unsafe extern "C" {
        fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
        fn bind(fd: c_int, address: *const c_void, size: u32) -> c_int;
    }

    pub(super) struct Source(File);

    impl Source {
        pub(super) fn open() -> Option<Self> {
            let address = Address {
                family: AF_NETLINK,
                pad: 0,
                pid: 0,
                groups: GROUPS,
            };
            // SAFETY: Plain integers; the result is checked.
            let fd = unsafe { socket(c_int::from(AF_NETLINK), SOCK_RAW_CLOEXEC, NETLINK_ROUTE) };
            if fd < 0 {
                return None;
            }
            // SAFETY: `fd` was just opened here and nobody else closes it.
            let file = unsafe { File::from_raw_fd(fd) };
            let size = u32::try_from(size_of::<Address>()).ok()?;
            // SAFETY: `address` is alive and `size` is its size.
            let bound = unsafe { bind(file.as_raw_fd(), (&raw const address).cast(), size) };
            (bound == 0).then_some(Self(file))
        }

        pub(super) fn wait(&mut self) -> bool {
            // A burst that was too long to keep is a change as well (ENOBUFS).
            match self.0.read(&mut [0; 8192]) {
                Ok(n) => n > 0,
                Err(e) => e.raw_os_error() == Some(105),
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod imp {
    pub(super) struct Source;

    impl Source {
        pub(super) fn open() -> Option<Self> {
            None
        }
        pub(super) fn wait(&mut self) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_offers_its_notices() {
        assert!(imp::Source::open().is_some());
    }
}
