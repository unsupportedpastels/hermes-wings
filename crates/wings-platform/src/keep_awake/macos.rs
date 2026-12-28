//! macOS keep-awake: an IOKit power assertion matching Hermes Desktop's
//! `prevent-app-suspension` blocker (`kIOPMAssertionTypePreventUserIdleSystemSleep`).
//! Platform-only: compiled on macOS.
#[cfg(not(test))]
use std::ffi::{CStr, c_char, c_void};
#[cfg(not(test))]
use std::ptr::NonNull;

#[cfg(not(test))]
type CFStringRef = *const c_void;
#[cfg(not(test))]
type CFAllocatorRef = *const c_void;
type IOPMAssertionID = u32;
type IOReturn = i32;

#[cfg(not(test))]
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
#[cfg(not(test))]
const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
#[cfg(not(test))]
const K_IO_RETURN_SUCCESS: IOReturn = 0;

#[cfg(not(test))]
#[link(name = "CoreFoundation", kind = "framework")]
// SAFETY: Declarations match the standard macOS CoreFoundation C ABI.
unsafe extern "C" {
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
// SAFETY: Declarations match the standard macOS IOKit power assertion C ABI.
unsafe extern "C" {
    #[cfg(not(test))]
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: u32,
        assertion_name: CFStringRef,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;
    fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
}

/// Owned non-null CFString, released on drop.
#[cfg(not(test))]
struct CfString(NonNull<c_void>);

#[cfg(not(test))]
impl CfString {
    fn new(s: &'static CStr) -> Option<Self> {
        let alloc = std::ptr::null();
        // SAFETY: `s` is a NUL-terminated static C string; a null allocator means default.
        let r = unsafe { CFStringCreateWithCString(alloc, s.as_ptr(), K_CF_STRING_ENCODING_UTF8) };
        NonNull::new(r.cast_mut()).map(Self)
    }
}

#[cfg(not(test))]
impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: `self.0` is non-null and we own the +1 reference from CFStringCreateWithCString.
        unsafe { CFRelease(self.0.as_ptr().cast_const()) }
    }
}

#[derive(Default)]
pub(super) struct Assertion {
    id: Option<IOPMAssertionID>,
}

impl super::PowerBlocker for Assertion {
    fn start(&mut self) -> bool {
        #[cfg(test)]
        panic!("real IOKit power assertion reached in a test; use RecordingBlocker");
        #[cfg(not(test))]
        {
            if crate::real_web_view_denied() {
                return false;
            }
            if self.id.is_some() {
                return true;
            }
            let (Some(kind), Some(name)) = (
                CfString::new(c"PreventUserIdleSystemSleep"),
                CfString::new(c"Hermes is working"),
            ) else {
                return false;
            };
            let mut id: IOPMAssertionID = 0;
            // SAFETY: both CFStrings are non-null and live for the call; `id` is a valid out-pointer.
            let rc = unsafe {
                IOPMAssertionCreateWithName(
                    kind.0.as_ptr().cast_const(),
                    K_IOPM_ASSERTION_LEVEL_ON,
                    name.0.as_ptr().cast_const(),
                    &mut id,
                )
            };
            if rc == K_IO_RETURN_SUCCESS {
                self.id = Some(id);
            }
            self.id.is_some()
        }
    }

    fn stop(&mut self) {
        if let Some(id) = self.id.take() {
            // SAFETY: `id` came from a successful IOPMAssertionCreateWithName and is released once.
            unsafe {
                IOPMAssertionRelease(id);
            }
        }
    }
}

impl Drop for Assertion {
    fn drop(&mut self) {
        super::PowerBlocker::stop(self);
    }
}
