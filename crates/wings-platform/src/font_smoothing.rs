//! Process-scoped macOS font-smoothing override and Reduce Motion query (zero extra crates).
//!
//! [`disable_default_smoothing`] registers `AppleFontSmoothing = 0` in `NSUserDefaults`'s
//! volatile registration domain before `gpui_platform::application()` starts so GPUI
//! `0.3.0` matches Hermes Desktop's antialiased text rendering without writing any plist
//! to disk. [`prefers_reduced_motion`] reads `com.apple.universalaccess`'s `reduceMotion`
//! preference via CoreFoundation without initializing AppKit. On non-macOS targets,
//! `disable_default_smoothing` is a no-op and `prefers_reduced_motion` returns `false`.

/// Registers `AppleFontSmoothing = 0` in the process-scoped `NSUserDefaults`
/// registration domain on macOS; no-op elsewhere.
///
/// Call before `gpui_platform::application()`. Because `registerDefaults:` writes only
/// to the in-memory registration domain, no user plist is modified and explicit user
/// preferences continue to take precedence. Safe to call more than once.
pub fn disable_default_smoothing() {
    #[cfg(target_os = "macos")]
    macos::disable_default_smoothing();
}

/// Returns `true` when macOS Reduce Motion (`com.apple.universalaccess` / `reduceMotion`)
/// is enabled; returns `false` on non-macOS targets and whenever the key is unset.
///
/// Reads via CoreFoundation `CFPreferencesCopyAppValue` (accepting `CFBoolean` and
/// integer `CFNumber` values) so it stays strictly headless without initializing AppKit.
pub fn prefers_reduced_motion() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::prefers_reduced_motion()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, c_char, c_long, c_ulong, c_void};
    use std::{mem, ptr};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFTypeID = c_ulong;
    type CFNumberType = c_long;
    type Boolean = u8;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: CFNumberType = 4;

    // SAFETY: Non-variadic `objc_msgSend` signature for `(id, SEL) -> id`.
    type MsgSend0 = unsafe extern "C" fn(Id, Sel) -> Id;
    // SAFETY: Non-variadic `objc_msgSend` signature for `(id, SEL, const char *) -> id`.
    type MsgSendCStr = unsafe extern "C" fn(Id, Sel, *const c_char) -> Id;
    // SAFETY: Non-variadic `objc_msgSend` signature for `(id, SEL, NSInteger) -> id`.
    type MsgSendInt = unsafe extern "C" fn(Id, Sel, isize) -> Id;
    // SAFETY: Non-variadic `objc_msgSend` signature for `(id, SEL, id, id) -> id`.
    type MsgSend2 = unsafe extern "C" fn(Id, Sel, Id, Id) -> Id;
    // SAFETY: Non-variadic `objc_msgSend` signature for `(id, SEL, id) -> void`.
    type MsgSendVoid1 = unsafe extern "C" fn(Id, Sel, Id);

    #[link(name = "Foundation", kind = "framework")]
    // SAFETY: Links system Foundation.framework on macOS; no symbols are declared here.
    unsafe extern "C" {}

    #[link(name = "CoreFoundation", kind = "framework")]
    // SAFETY: Declarations match the standard macOS CoreFoundation C ABI.
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: CFAllocatorRef,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFBooleanGetTypeID() -> CFTypeID;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> Boolean;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: CFNumberType,
            value_ptr: *mut c_void,
        ) -> Boolean;
        fn CFRelease(cf: CFTypeRef);
        #[cfg(test)]
        static kCFBooleanTrue: CFTypeRef;
        #[cfg(test)]
        static kCFBooleanFalse: CFTypeRef;
        #[cfg(test)]
        fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: CFNumberType,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
    }

    #[link(name = "objc")]
    // SAFETY: Declarations match the macOS Objective-C runtime (`libobjc`) C ABI.
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
        fn objc_msgSend();
    }

    struct AutoreleasePool(ptr::NonNull<c_void>);

    impl AutoreleasePool {
        fn from_raw(pool: *mut c_void) -> Option<Self> {
            ptr::NonNull::new(pool).map(Self)
        }

        fn push() -> Option<Self> {
            // SAFETY: `objc_autoreleasePoolPush` returns an opaque thread-local pool token or
            // null; `from_raw` wraps only non-null tokens so `Drop` never pops null.
            let pool = unsafe { objc_autoreleasePoolPush() };
            Self::from_raw(pool)
        }
    }

    impl Drop for AutoreleasePool {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null pool token returned by `objc_autoreleasePoolPush` on
            // this thread and is popped once in LIFO order.
            unsafe { objc_autoreleasePoolPop(self.0.as_ptr()) };
        }
    }

    fn non_null(raw: *mut c_void) -> Option<*mut c_void> {
        ptr::NonNull::new(raw).map(ptr::NonNull::as_ptr)
    }

    fn get_class(name: &CStr) -> Option<Id> {
        // SAFETY: `name` is a valid NUL-terminated C string; returns a class pointer or null.
        non_null(unsafe { objc_getClass(name.as_ptr()) })
    }

    fn get_sel(name: &CStr) -> Option<Sel> {
        // SAFETY: `name` is a valid NUL-terminated C string; returns a selector pointer or null.
        non_null(unsafe { sel_registerName(name.as_ptr()) })
    }

    pub(super) fn disable_default_smoothing() {
        let _ = register_defaults();
    }

    fn register_defaults() -> Option<()> {
        let _pool = AutoreleasePool::push()?;

        let cls_defaults = get_class(c"NSUserDefaults")?;
        let cls_string = get_class(c"NSString")?;
        let cls_number = get_class(c"NSNumber")?;
        let cls_dict = get_class(c"NSDictionary")?;

        let sel_standard = get_sel(c"standardUserDefaults")?;
        let sel_utf8 = get_sel(c"stringWithUTF8String:")?;
        let sel_int = get_sel(c"numberWithInteger:")?;
        let sel_dict = get_sel(c"dictionaryWithObject:forKey:")?;
        let sel_register = get_sel(c"registerDefaults:")?;

        let raw: *const () = objc_msgSend as *const ();

        // SAFETY: `objc_msgSend` is cast to the exact non-variadic ABI of
        // `+[NSUserDefaults standardUserDefaults]`; receiver and selector are non-null.
        let defaults = non_null(unsafe {
            let send = mem::transmute::<*const (), MsgSend0>(raw);
            send(cls_defaults, sel_standard)
        })?;

        // SAFETY: `objc_msgSend` is cast to the exact non-variadic ABI of
        // `+[NSString stringWithUTF8String:]`; receiver, selector, and UTF-8 C string are valid.
        let key = non_null(unsafe {
            let send = mem::transmute::<*const (), MsgSendCStr>(raw);
            send(cls_string, sel_utf8, c"AppleFontSmoothing".as_ptr())
        })?;

        // SAFETY: `objc_msgSend` is cast to the exact non-variadic ABI of
        // `+[NSNumber numberWithInteger:]`; receiver and selector are non-null.
        let value = non_null(unsafe {
            let send = mem::transmute::<*const (), MsgSendInt>(raw);
            send(cls_number, sel_int, 0)
        })?;

        // SAFETY: `objc_msgSend` is cast to the exact non-variadic ABI of
        // `+[NSDictionary dictionaryWithObject:forKey:]`; all pointers are non-null and
        // autoreleased values remain live in `_pool`.
        let dict = non_null(unsafe {
            let send = mem::transmute::<*const (), MsgSend2>(raw);
            send(cls_dict, sel_dict, value, key)
        })?;

        // SAFETY: `objc_msgSend` is cast to the exact non-variadic ABI of
        // `-[NSUserDefaults registerDefaults:]`; receiver, selector, and `dict` are non-null
        // and remain live in `_pool` for the duration of the call.
        unsafe {
            let send = mem::transmute::<*const (), MsgSendVoid1>(raw);
            send(defaults, sel_register, dict);
        }

        Some(())
    }

    struct CfOwned(ptr::NonNull<c_void>);

    impl CfOwned {
        fn from_raw(raw: CFTypeRef) -> Option<Self> {
            ptr::NonNull::new(raw.cast_mut()).map(Self)
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0.as_ptr().cast_const()
        }

        fn string(value: &CStr) -> Option<Self> {
            // SAFETY: `value` is a valid NUL-terminated UTF-8 C string; a null allocator selects
            // `kCFAllocatorDefault`, and any non-null +1 return value is owned by `CfOwned`.
            let raw = unsafe {
                CFStringCreateWithCString(ptr::null(), value.as_ptr(), K_CF_STRING_ENCODING_UTF8)
            };
            Self::from_raw(raw)
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null CoreFoundation object with a +1 retain count owned
            // exclusively by this guard.
            unsafe { CFRelease(self.as_ptr()) };
        }
    }

    fn cf_value_as_bool(value: CFTypeRef) -> bool {
        if value.is_null() {
            return false;
        }
        // SAFETY: `value` is a non-null CoreFoundation object reference.
        let type_id = unsafe { CFGetTypeID(value) };
        // SAFETY: `CFBooleanGetTypeID` returns the process-constant type ID for `CFBoolean`.
        let bool_type = unsafe { CFBooleanGetTypeID() };
        if type_id == bool_type {
            // SAFETY: `type_id` matched `CFBooleanGetTypeID()`, so `value` is a `CFBooleanRef`.
            let flag = unsafe { CFBooleanGetValue(value) };
            return flag != 0;
        }
        // SAFETY: `CFNumberGetTypeID` returns the process-constant type ID for `CFNumber`.
        let number_type = unsafe { CFNumberGetTypeID() };
        if type_id == number_type {
            let mut number: i64 = 0;
            // SAFETY: `type_id` matched `CFNumberGetTypeID()`, so `value` is a `CFNumberRef`,
            // and `number` is a valid writable `i64` matching `kCFNumberSInt64Type`.
            let ok = unsafe {
                CFNumberGetValue(value, K_CF_NUMBER_SINT64_TYPE, (&raw mut number).cast())
            };
            return ok != 0 && number != 0;
        }
        false
    }

    pub(super) fn read_bool_pref(domain: &CStr, key: &CStr) -> bool {
        let Some(cf_domain) = CfOwned::string(domain) else {
            return false;
        };
        let Some(cf_key) = CfOwned::string(key) else {
            return false;
        };
        // SAFETY: `cf_key` and `cf_domain` hold valid non-null `CFStringRef` values for the
        // duration of the call; any non-null result follows the Create Rule (+1 owned).
        let raw = unsafe { CFPreferencesCopyAppValue(cf_key.as_ptr(), cf_domain.as_ptr()) };
        let Some(value) = CfOwned::from_raw(raw) else {
            return false;
        };
        cf_value_as_bool(value.as_ptr())
    }

    pub(super) fn prefers_reduced_motion() -> bool {
        read_bool_pref(c"com.apple.universalaccess", c"reduceMotion")
    }

    #[cfg(test)]
    pub(super) fn assert_cf_bool_decoding() {
        assert!(CfOwned::from_raw(ptr::null()).is_none());
        assert!(!cf_value_as_bool(ptr::null()));
        // SAFETY: `kCFBooleanTrue` and `kCFBooleanFalse` are immortal singletons exported by
        // CoreFoundation.framework.
        let (cf_true, cf_false) = unsafe { (kCFBooleanTrue, kCFBooleanFalse) };
        assert!(cf_value_as_bool(cf_true));
        assert!(!cf_value_as_bool(cf_false));

        let one: i64 = 1;
        // SAFETY: `one` is a valid `i64` matching `kCFNumberSInt64Type`; null allocator selects
        // `kCFAllocatorDefault`, and any non-null +1 result is owned by `CfOwned`.
        let raw_one = unsafe {
            CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT64_TYPE,
                (&raw const one).cast(),
            )
        };
        let cf_one = CfOwned::from_raw(raw_one).expect("CFNumberCreate(1) should succeed");

        let zero: i64 = 0;
        // SAFETY: `zero` is a valid `i64` matching `kCFNumberSInt64Type`; null allocator selects
        // `kCFAllocatorDefault`, and any non-null +1 result is owned by `CfOwned`.
        let raw_zero = unsafe {
            CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT64_TYPE,
                (&raw const zero).cast(),
            )
        };
        let cf_zero = CfOwned::from_raw(raw_zero).expect("CFNumberCreate(0) should succeed");

        let cf_str = CfOwned::string(c"1").expect("CFStringCreateWithCString should succeed");
        assert!(cf_value_as_bool(cf_one.as_ptr()));
        assert!(!cf_value_as_bool(cf_zero.as_ptr()));
        assert!(!cf_value_as_bool(cf_str.as_ptr()));
    }

    #[cfg(test)]
    pub(super) fn assert_autorelease_pool_rejects_null() {
        assert!(AutoreleasePool::from_raw(ptr::null_mut()).is_none());
        assert!(non_null(ptr::null_mut()).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::{disable_default_smoothing, prefers_reduced_motion};

    #[test]
    fn disable_default_smoothing_is_safe_and_idempotent() {
        disable_default_smoothing();
        disable_default_smoothing();
    }

    #[test]
    fn prefers_reduced_motion_is_safe_and_defaults_false_when_unset() {
        let first = prefers_reduced_motion();
        let second = prefers_reduced_motion();
        assert_eq!(first, second);
        #[cfg(not(target_os = "macos"))]
        assert!(!first);
        #[cfg(target_os = "macos")]
        {
            println!("prefers_reduced_motion={first}");
            assert!(!super::macos::read_bool_pref(
                c"com.hermes.wings.unset-reduce-motion-test",
                c"reduceMotion",
            ));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cf_value_as_bool_handles_booleans_numbers_and_other_types() {
        super::macos::assert_cf_bool_decoding();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn autorelease_pool_from_raw_rejects_null() {
        super::macos::assert_autorelease_pool_rejects_null();
    }
}
