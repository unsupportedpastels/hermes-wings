//! `CGWindowListCopyWindowInfo`, read through its toll-free bridge to `NSArray`.

use std::ffi::{CStr, c_char, c_void};

use super::{Bounds, Listing, OpenWindow};

type Id = *mut c_void;
type Sel = *mut c_void;

/// `kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements`.
const ON_SCREEN: u32 = 1 | 1 << 4;
/// Smaller ones are status bars and link hints, not windows a person means.
const MIN_SIDE: f64 = 50.0;

#[link(name = "CoreGraphics", kind = "framework")]
// SAFETY: Declarations match `CGWindow.h`; the permission check never prompts.
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> Id;
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "Foundation", kind = "framework")]
// SAFETY: Declares nothing; it only links Foundation, which defines `NSString`.
unsafe extern "C" {}

// SAFETY: Method type of `objc_msgSend` before it is cast to the called method's real type.
type Imp = unsafe extern "C" fn();
// SAFETY: C ABI of a no-argument method returning an object (or pointer).
type GetId = unsafe extern "C" fn(Id, Sel) -> Id;
// SAFETY: C ABI of a no-argument method returning `NSUInteger`.
type GetLen = unsafe extern "C" fn(Id, Sel) -> usize;
// SAFETY: C ABI of `-[NSNumber doubleValue]`.
type GetDouble = unsafe extern "C" fn(Id, Sel) -> f64;
// SAFETY: C ABI of `+[NSString stringWithUTF8String:]`.
type FromUtf8 = unsafe extern "C" fn(Id, Sel, *const c_char) -> Id;
// SAFETY: C ABI of `-[NSArray objectAtIndex:]`.
type AtIndex = unsafe extern "C" fn(Id, Sel, usize) -> Id;
// SAFETY: C ABI of `-[NSDictionary objectForKey:]`.
type ForKey = unsafe extern "C" fn(Id, Sel, Id) -> Id;

#[link(name = "objc")]
// SAFETY: Declarations match the Objective-C runtime ABI in `objc/runtime.h` and `message.h`.
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_release(obj: Id);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

struct Pool(*mut c_void);

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: `self.0` is this thread's innermost pool, popped exactly once.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

fn sel(name: &CStr) -> Sel {
    // SAFETY: `name` is NUL-terminated and the runtime copies it.
    unsafe { sel_registerName(name.as_ptr()) }
}

/// The value under `key`, or null.
///
/// # Safety
/// `dict` must be null or a live `NSDictionary`.
// SAFETY: See `# Safety`; callers pass entries of the window list.
unsafe fn get(dict: Id, key: &CStr) -> Id {
    // SAFETY: The class exists, `key` is NUL-terminated and copied, and messaging null is null.
    unsafe {
        let make = std::mem::transmute::<Imp, FromUtf8>(objc_msgSend as Imp);
        let class = objc_getClass(c"NSString".as_ptr());
        let key = make(class, sel(c"stringWithUTF8String:"), key.as_ptr());
        let find = std::mem::transmute::<Imp, ForKey>(objc_msgSend as Imp);
        find(dict, sel(c"objectForKey:"), key)
    }
}

/// # Safety
/// `dict` must be null or a live `NSDictionary` whose `key` holds an `NSNumber`, if anything.
// SAFETY: See `# Safety`; callers use keys `CGWindow.h` documents as numbers.
unsafe fn number(dict: Id, key: &CStr) -> f64 {
    // SAFETY: The value is an `NSNumber`; null is not messaged.
    unsafe {
        let value = get(dict, key);
        if value.is_null() {
            return 0.0;
        }
        let f = std::mem::transmute::<Imp, GetDouble>(objc_msgSend as Imp);
        f(value, sel(c"doubleValue"))
    }
}

/// # Safety
/// `dict` must be null or a live `NSDictionary` whose `key` holds an `NSString`, if anything.
// SAFETY: See `# Safety`; callers use keys `CGWindow.h` documents as strings.
unsafe fn text(dict: Id, key: &CStr) -> String {
    // SAFETY: The value is an `NSString`, whose UTF-8 buffer lives as long as the pool.
    unsafe {
        let f = std::mem::transmute::<Imp, GetId>(objc_msgSend as Imp);
        let utf8 = f(get(dict, key), sel(c"UTF8String"))
            .cast_const()
            .cast::<c_char>();
        if utf8.is_null() {
            return String::new();
        }
        CStr::from_ptr(utf8).to_string_lossy().into_owned()
    }
}

pub(super) fn list(_: u32) -> Result<Listing, String> {
    // SAFETY: Pushing a pool has no preconditions; `Drop` pops it on the same thread, after the
    // list below is released.
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    // SAFETY: Neither call has preconditions; the list is null or an owned array.
    let (list, titles) = unsafe {
        (
            CGWindowListCopyWindowInfo(ON_SCREEN, 0),
            CGPreflightScreenCaptureAccess(),
        )
    };
    if list.is_null() {
        return Err("Could not enumerate windows: the system returned no window list.".to_owned());
    }
    let mut windows = Vec::new();
    // SAFETY: `list` is a live `NSArray` of `NSDictionary` until the release at the end, and
    // every key is read as the type `CGWindow.h` documents.
    unsafe {
        let count = std::mem::transmute::<Imp, GetLen>(objc_msgSend as Imp);
        let at = std::mem::transmute::<Imp, AtIndex>(objc_msgSend as Imp);
        for i in 0..count(list, sel(c"count")) {
            let info = at(list, sel(c"objectAtIndex:"), i);
            let frame = get(info, c"kCGWindowBounds");
            let bounds = Bounds {
                x: number(frame, c"X"),
                y: number(frame, c"Y"),
                width: number(frame, c"Width"),
                height: number(frame, c"Height"),
            };
            let seen = number(info, c"kCGWindowAlpha") > 0.0;
            if !seen || bounds.width < MIN_SIDE || bounds.height < MIN_SIDE {
                continue;
            }
            windows.push(OpenWindow {
                app: text(info, c"kCGWindowOwnerName"),
                title: if titles {
                    text(info, c"kCGWindowName")
                } else {
                    String::new()
                },
                id: number(info, c"kCGWindowNumber") as u64,
                pid: number(info, c"kCGWindowOwnerPID") as u32,
                bounds,
            });
        }
        objc_release(list);
    }
    Ok(Listing {
        windows,
        own: None,
        titles_hidden: !titles,
    })
}
