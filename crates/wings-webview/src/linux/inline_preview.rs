//! Ephemeral `WebKitGTK` 4.1 context creation and inline preview download denial.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use super::env;
use super::ffi::{Error, OpaquePtr, WebKitApi, guarded, load_api};

const RTLD_LAZY: c_int = 1;
const RTLD_LOCAL: c_int = 0;

#[link(name = "dl")]
// SAFETY: Declares POSIX `dlopen`/`dlsym` symbols from `libdl`/glibc matching `dlfcn.h`.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

// SAFETY: Matches `WebKitWebContext *webkit_web_context_new_ephemeral(void)` in WebKitGTK 4.1.
type NewEphemeralFn = unsafe extern "C" fn() -> OpaquePtr;

fn resolve_new_ephemeral() -> Result<NewEphemeralFn, Error> {
    static SYM: OnceLock<Result<NewEphemeralFn, Error>> = OnceLock::new();
    match SYM.get_or_init(|| {
        const SONAME: &CStr = c"libwebkit2gtk-4.1.so.0";
        const NAME: &CStr = c"webkit_web_context_new_ephemeral";
        // SAFETY: `SONAME` is a static NUL-terminated C string; handle is kept open intentionally
        // because GLib `GType` registrations are process-global.
        let handle = unsafe { dlopen(SONAME.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if handle.is_null() {
            return Err(Error::Unavailable(
                "failed to open libwebkit2gtk-4.1.so.0 for ephemeral context".to_owned(),
            ));
        }
        // SAFETY: `handle` is live and `NAME` is a static NUL-terminated C string.
        let raw = unsafe { dlsym(handle, NAME.as_ptr()) };
        if raw.is_null() {
            return Err(Error::InitFailed(
                "missing symbol webkit_web_context_new_ephemeral".to_owned(),
            ));
        }
        // SAFETY: `raw` is a non-null function pointer matching `NewEphemeralFn`'s C ABI.
        let f = unsafe { core::mem::transmute_copy::<*mut c_void, NewEphemeralFn>(&raw) };
        Ok(f)
    }) {
        Ok(f) => Ok(*f),
        Err(err) => Err(err.clone()),
    }
}

/// Creates a strictly ephemeral (in-memory) `WebKitWebContext*` without creating
/// any persistent XDG data/cache directories. Fails closed if the symbol is
/// absent rather than falling back to disk-backed storage.
///
/// # Safety
/// Must run on the GTK main thread after `init_gtk_x11`. Caller owns the
/// returned context reference (`data_manager` is null).
// SAFETY: Caller invokes on the GTK main thread and unrefs the returned `WebKitWebContext*`.
pub(super) unsafe fn create_ephemeral_web_context(
    api: &WebKitApi,
) -> Result<(OpaquePtr, OpaquePtr), Error> {
    let new_ephemeral = resolve_new_ephemeral()?;
    // SAFETY: `new_ephemeral` is a verified `webkit_web_context_new_ephemeral` pointer on GTK main thread.
    let context = unsafe { new_ephemeral() };
    if context.is_null() {
        return Err(Error::InitFailed(
            "webkit_web_context_new_ephemeral returned null".to_owned(),
        ));
    }
    let disable_sandbox = env::env_flag_enabled(
        std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").as_deref(),
    );
    // SAFETY: `context` is live and uniquely owned here on the GTK main thread.
    unsafe {
        if !disable_sandbox {
            (api.webkit_web_context_set_sandbox_enabled)(context, 1);
        }
        (api.webkit_web_context_set_automation_allowed)(context, 0);
    }
    Ok((ptr::null_mut(), context))
}

/// Immediately cancels every `WebKitWebContext::download-started` event on an
/// inline preview webview without prompting or writing to disk.
pub(super) extern "C" fn on_inline_download_started(
    _context: OpaquePtr,
    download: OpaquePtr,
    _user_data: OpaquePtr,
) {
    guarded((), || {
        if !download.is_null()
            && let Ok(api) = load_api()
        {
            // SAFETY: `download` is a live `WebKitDownload*` during `download-started`.
            unsafe { (api.webkit_download_cancel)(download) };
        }
    });
}
