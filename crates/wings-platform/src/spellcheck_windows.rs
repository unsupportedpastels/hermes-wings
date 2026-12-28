//! Windows spelling backend over the `ISpellChecker` COM service (Windows 8 and later).

use core::ffi::c_void;
use std::ptr::null_mut;

use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IEnumString,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR};

const CLSID_SPELL_CHECKER_FACTORY: GUID = GUID::from_u128(0x7ab36653_1796_484b_bdfa_e74f1db7c1dc);
const IID_SPELL_CHECKER_FACTORY: GUID = GUID::from_u128(0x8e018a9d_2415_4677_bf08_794ea61f94bb);
const FALLBACK_LANG: &str = "en-US";
const LOCALE_NAME_MAX: usize = 85;
/// Upper bound on suggestions read before the caller trims the list.
const MAX_READ: usize = 32;

type Raw = *mut c_void;
// SAFETY: COM ABI of `ISpellCheckerFactory::IsSupported`.
type IsSupported = unsafe extern "system" fn(Raw, PCWSTR, *mut BOOL) -> HRESULT;
// SAFETY: COM ABI shared by `CreateSpellChecker`, `Check`, and `Suggest`: text in, object out.
type TextToObject = unsafe extern "system" fn(Raw, PCWSTR, *mut Raw) -> HRESULT;
// SAFETY: COM ABI of `IEnumSpellingError::Next`.
type NextError = unsafe extern "system" fn(Raw, *mut Raw) -> HRESULT;

/// `ISpellCheckerFactory` slots in `spellcheck.h` order.
#[repr(C)]
struct FactoryVtbl {
    unknown: [usize; 3],
    supported_languages: usize,
    is_supported: IsSupported,
    create: TextToObject,
}

/// Leading `ISpellChecker` slots in `spellcheck.h` order.
#[repr(C)]
struct CheckerVtbl {
    unknown: [usize; 3],
    language_tag: usize,
    check: TextToObject,
    suggest: TextToObject,
}

/// `IEnumSpellingError` slots in `spellcheck.h` order.
#[repr(C)]
struct ErrorsVtbl {
    unknown: [usize; 3],
    next: NextError,
}

#[link(name = "kernel32")]
// SAFETY: Declaration matches `GetUserDefaultLocaleName` in `winnls.h`.
unsafe extern "system" {
    fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
}

/// Balances a successful `CoInitializeEx`; `false` when the thread was already initialized in
/// another mode, which needs no matching release.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Option<Self> {
        // SAFETY: Initializes COM on the current thread; the reserved parameter is null.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        (hr.is_ok() || hr == RPC_E_CHANGED_MODE).then_some(Self(hr.is_ok()))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances `init` on this thread after every interface has been released.
            unsafe { CoUninitialize() };
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Takes ownership of an interface pointer returned through an out-parameter.
///
/// # Safety
/// `raw` must be null or carry one COM reference the caller owns.
// SAFETY: See `# Safety`; every caller passes a COM out-parameter it just received.
unsafe fn own(hr: HRESULT, raw: Raw) -> Option<IUnknown> {
    // SAFETY: Non-null pointers carry one owned reference, released when the value drops.
    unsafe { (hr.is_ok() && !raw.is_null()).then(|| IUnknown::from_raw(raw)) }
}

/// Views the vtable of `obj` as `V`.
///
/// # Safety
/// `obj` must point at an interface whose vtable begins with the layout of `V`.
// SAFETY: See `# Safety`; every caller names the vtable of the interface it holds.
unsafe fn vtbl<V>(obj: &IUnknown) -> &V {
    // SAFETY: Every COM object starts with a pointer to its vtable, which outlives the object.
    unsafe { &**obj.as_raw().cast::<*const V>() }
}

fn user_locale() -> Option<Vec<u16>> {
    let mut buf = vec![0u16; LOCALE_NAME_MAX];
    // SAFETY: `buf` is writable for the length passed.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), LOCALE_NAME_MAX as i32) };
    (len > 1).then_some(buf)
}

fn open_checker() -> Option<IUnknown> {
    let (clsid, ctx) = (&CLSID_SPELL_CHECKER_FACTORY, CLSCTX_INPROC_SERVER);
    // SAFETY: COM is initialized on this thread by the caller's `ComGuard`.
    let unknown: IUnknown = unsafe { CoCreateInstance(clsid, None, ctx) }.ok()?;
    let mut raw = null_mut();
    // SAFETY: `raw` receives an owned `ISpellCheckerFactory` reference on success.
    let factory = unsafe {
        let hr = unknown.query(&IID_SPELL_CHECKER_FACTORY, &mut raw);
        own(hr, raw)?
    };
    // SAFETY: `factory` was queried by the `ISpellCheckerFactory` interface id.
    let table = unsafe { vtbl::<FactoryVtbl>(&factory) };
    user_locale()
        .into_iter()
        .chain(Some(wide(FALLBACK_LANG)))
        .find_map(|lang| {
            let tag = PCWSTR(lang.as_ptr());
            let (mut supported, mut raw) = (BOOL(0), null_mut());
            // SAFETY: `tag` is NUL-terminated and both out-pointers are writable.
            unsafe {
                let hr = (table.is_supported)(factory.as_raw(), tag, &mut supported);
                if hr.is_err() || !supported.as_bool() {
                    return None;
                }
                let hr = (table.create)(factory.as_raw(), tag, &mut raw);
                own(hr, raw)
            }
        })
}

pub(super) fn available() -> bool {
    ComGuard::init().is_some_and(|_com| open_checker().is_some())
}

pub(super) fn check(word: &str) -> Option<Vec<String>> {
    let _com = ComGuard::init()?;
    let checker = open_checker()?;
    let text = wide(word);
    let text = PCWSTR(text.as_ptr());
    // SAFETY: `checker` came from `CreateSpellChecker`, so it is an `ISpellChecker`.
    let table = unsafe { vtbl::<CheckerVtbl>(&checker) };
    let mut raw = null_mut();
    // SAFETY: `text` is NUL-terminated and `raw` receives an owned `IEnumSpellingError`.
    let errors = unsafe {
        let hr = (table.check)(checker.as_raw(), text, &mut raw);
        own(hr, raw)?
    };
    let mut raw = null_mut();
    // SAFETY: `errors` is an `IEnumSpellingError`; `Next` yields an owned error or `S_FALSE`.
    let found = unsafe {
        let hr = (vtbl::<ErrorsVtbl>(&errors).next)(errors.as_raw(), &mut raw);
        own(hr, raw).is_some() && hr == S_OK
    };
    if !found {
        return None;
    }
    let mut raw = null_mut();
    // SAFETY: `text` is NUL-terminated and `raw` receives an owned `IEnumString`.
    let list = unsafe {
        let hr = (table.suggest)(checker.as_raw(), text, &mut raw);
        own(hr, raw)
    };
    let list = list.and_then(|l| l.cast::<IEnumString>().ok());
    Some(list.map(|l| read_strings(&l)).unwrap_or_default())
}

fn read_strings(list: &IEnumString) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < MAX_READ {
        let (mut item, mut got) = ([PWSTR::null()], 0u32);
        // SAFETY: `item` and `got` are writable; each returned string is owned by us.
        let hr = unsafe { list.Next(&mut item, Some(&mut got)) };
        if hr != S_OK || got == 0 || item[0].is_null() {
            break;
        }
        // SAFETY: `item[0]` is a NUL-terminated COM string, freed once after copying.
        unsafe {
            if let Ok(s) = item[0].to_string() {
                out.push(s);
            }
            CoTaskMemFree(Some(item[0].as_ptr().cast_const().cast()));
        }
    }
    out
}
