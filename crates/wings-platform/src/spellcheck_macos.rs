//! macOS spelling backend over AppKit's shared `NSSpellChecker`.
//!
//! `NSSpellChecker` belongs to the main thread, so lookups elsewhere report nothing.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null_mut;

type Id = *mut c_void;
type Sel = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct NsRange {
    location: usize,
    length: usize,
}

#[link(name = "AppKit", kind = "framework")]
// SAFETY: Declares nothing; it only links AppKit, which defines `NSSpellChecker`.
unsafe extern "C" {}

// SAFETY: Method type of `objc_msgSend` before it is cast to the called method's real type.
type Imp = unsafe extern "C" fn();
// SAFETY: C ABI of a no-argument method returning an object (or pointer).
type GetId = unsafe extern "C" fn(Id, Sel) -> Id;
// SAFETY: C ABI of a no-argument method returning `NSUInteger`.
type GetLen = unsafe extern "C" fn(Id, Sel) -> usize;
// SAFETY: C ABI of `+[NSString stringWithUTF8String:]`.
type FromUtf8 = unsafe extern "C" fn(Id, Sel, *const c_char) -> Id;
// SAFETY: C ABI of `-[NSArray objectAtIndex:]`.
type AtIndex = unsafe extern "C" fn(Id, Sel, usize) -> Id;
// SAFETY: C ABI of `-[NSSpellChecker checkSpellingOfString:startingAt:]`.
type CheckText = unsafe extern "C" fn(Id, Sel, Id, isize) -> NsRange;
// SAFETY: C ABI of `-guessesForWordRange:inString:language:inSpellDocumentWithTag:`.
type Guesses = unsafe extern "C" fn(Id, Sel, NsRange, Id, Id, isize) -> Id;

#[link(name = "objc")]
// SAFETY: Declarations match the Objective-C runtime ABI in `objc/runtime.h` and `message.h`.
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

// SAFETY: Declaration matches `pthread_main_np` in `pthread.h`.
unsafe extern "C" {
    fn pthread_main_np() -> c_int;
}

struct Pool(*mut c_void);

impl Pool {
    fn new() -> Self {
        // SAFETY: Pushing a pool has no preconditions; `Drop` pops it on the same thread.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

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

/// Sends a no-argument message returning an object.
///
/// # Safety
/// `obj` must be null or a live object or class whose `name` method has that signature.
// SAFETY: See `# Safety`; callers pass objects whose method has this exact type.
unsafe fn send_id(obj: Id, name: &CStr) -> Id {
    // SAFETY: The caller guarantees the method type; messaging null returns null.
    unsafe {
        let f = std::mem::transmute::<Imp, GetId>(objc_msgSend as Imp);
        f(obj, sel(name))
    }
}

/// Sends a no-argument message returning `NSUInteger`.
///
/// # Safety
/// `obj` must be null or a live object whose `name` method has that signature.
// SAFETY: See `# Safety`; callers pass objects whose method has this exact type.
unsafe fn send_len(obj: Id, name: &CStr) -> usize {
    // SAFETY: The caller guarantees the method type; messaging null returns zero.
    unsafe {
        let f = std::mem::transmute::<Imp, GetLen>(objc_msgSend as Imp);
        f(obj, sel(name))
    }
}

fn shared_checker() -> Option<Id> {
    // SAFETY: `pthread_main_np` has no preconditions.
    if unsafe { pthread_main_np() } != 1 {
        return None;
    }
    // SAFETY: The class name is NUL-terminated and `+sharedSpellChecker` returns an object.
    let checker = unsafe {
        send_id(
            objc_getClass(c"NSSpellChecker".as_ptr()),
            c"sharedSpellChecker",
        )
    };
    (!checker.is_null()).then_some(checker)
}

fn ns_string(text: &str) -> Option<Id> {
    let text = CString::new(text).ok()?;
    // SAFETY: `+[NSString stringWithUTF8String:]` copies the NUL-terminated buffer and returns
    // an autoreleased string or null.
    let s = unsafe {
        let f = std::mem::transmute::<Imp, FromUtf8>(objc_msgSend as Imp);
        f(
            objc_getClass(c"NSString".as_ptr()),
            sel(c"stringWithUTF8String:"),
            text.as_ptr(),
        )
    };
    (!s.is_null()).then_some(s)
}

pub(super) fn available() -> bool {
    let _pool = Pool::new();
    shared_checker().is_some()
}

pub(super) fn check(word: &str) -> Option<Vec<String>> {
    let _pool = Pool::new();
    let checker = shared_checker()?;
    let text = ns_string(word)?;
    // SAFETY: `-checkSpellingOfString:startingAt:` takes a string and an `NSInteger` and
    // returns an `NSRange` by value; both objects are live inside `_pool`.
    let bad = unsafe {
        let f = std::mem::transmute::<Imp, CheckText>(objc_msgSend as Imp);
        f(checker, sel(c"checkSpellingOfString:startingAt:"), text, 0)
    };
    if bad.length == 0 {
        return None;
    }
    // SAFETY: `text` is a live `NSString`.
    let length = unsafe { send_len(text, c"length") };
    let whole = NsRange {
        location: 0,
        length,
    };
    // SAFETY: The range covers exactly `text`; a null language means the user's own and tag 0
    // means no document. The result is an autoreleased `NSArray` of `NSString`, or null.
    let guesses = unsafe {
        let f = std::mem::transmute::<Imp, Guesses>(objc_msgSend as Imp);
        f(
            checker,
            sel(c"guessesForWordRange:inString:language:inSpellDocumentWithTag:"),
            whole,
            text,
            null_mut(),
            0,
        )
    };
    // SAFETY: `guesses` is null or a live `NSArray`.
    let count = unsafe { send_len(guesses, c"count") };
    let words = (0..count)
        .filter_map(|i| {
            // SAFETY: `i` is below the array's count and its elements are `NSString`s, whose
            // `UTF8String` buffer lives as long as `_pool`.
            unsafe {
                let f = std::mem::transmute::<Imp, AtIndex>(objc_msgSend as Imp);
                let item = f(guesses, sel(c"objectAtIndex:"), i);
                let utf8 = send_id(item, c"UTF8String").cast_const().cast::<c_char>();
                (!utf8.is_null()).then(|| CStr::from_ptr(utf8).to_string_lossy().into_owned())
            }
        })
        .collect();
    Some(words)
}
