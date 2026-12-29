//! Runtime `dlopen` FFI table for `WebKitGTK` 4.1 and its companion libraries.
//!
//! Resolves symbols lazily without compile-time link dependencies on GTK or WebKit.
//! Loaded handles are intentionally never closed with `dlclose` because GLib `GType`
//! registrations are process-global and non-unloadable.

use std::ffi::{CStr, CString, OsString, c_char, c_int, c_uint, c_ulong, c_void};
use std::fmt;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

const RTLD_LAZY: c_int = 1;
const RTLD_LOCAL: c_int = 0;

/// Shared object name for `WebKitGTK` 4.1.
pub(super) const SONAME_WEBKIT: &str = "libwebkit2gtk-4.1.so.0";
/// Shared object name for `JavaScriptCoreGTK` 4.1.
pub(super) const SONAME_JSC: &str = "libjavascriptcoregtk-4.1.so.0";
/// Shared object name for `GTK` 3.
pub(super) const SONAME_GTK: &str = "libgtk-3.so.0";
/// Shared object name for `GDK` 3.
pub(super) const SONAME_GDK: &str = "libgdk-3.so.0";
/// Shared object name for `GLib` 2.
pub(super) const SONAME_GLIB: &str = "libglib-2.0.so.0";
/// Shared object name for `GObject` 2.
pub(super) const SONAME_GOBJECT: &str = "libgobject-2.0.so.0";
/// Shared object name for `GIO` 2.
pub(super) const SONAME_GIO: &str = "libgio-2.0.so.0";
/// Shared object name for `libsoup` 3.
pub(super) const SONAME_SOUP: &str = "libsoup-3.0.so.0";
/// Shared object name for `libX11`.
pub(super) const SONAME_X11: &str = "libX11.so.6";

/// Fundamental `GType` value for `gchararray` (`16 << 2`).
pub(super) const G_TYPE_STRING: usize = 16 << 2;
/// Fundamental `GType` value for `GObject` (`20 << 2`).
pub(super) const G_TYPE_OBJECT: usize = 20 << 2;
/// `G_PRIORITY_DEFAULT_IDLE` for `g_idle_add_full`.
pub(super) const G_PRIORITY_DEFAULT_IDLE: c_int = 200;
/// `GTK_WINDOW_TOPLEVEL`.
pub(super) const GTK_WINDOW_TOPLEVEL: c_int = 0;
/// `GTK_FILE_CHOOSER_ACTION_SAVE`.
pub(super) const GTK_FILE_CHOOSER_ACTION_SAVE: c_int = 1;
/// `GTK_RESPONSE_ACCEPT`.
pub(super) const GTK_RESPONSE_ACCEPT: c_int = -3;
/// `SOUP_MESSAGE_HEADERS_RESPONSE`.
pub(super) const SOUP_MESSAGE_HEADERS_RESPONSE: c_int = 1;
/// `WEBKIT_NETWORK_ERROR_FAILED`.
pub(super) const WEBKIT_NETWORK_ERROR_FAILED: c_int = 399;

/// `WebKitLoadEvent::STARTED`.
pub(super) const LOAD_STARTED: c_int = 0;
/// `WebKitLoadEvent::REDIRECTED`.
pub(super) const LOAD_REDIRECTED: c_int = 1;
/// `WebKitLoadEvent::COMMITTED`.
pub(super) const LOAD_COMMITTED: c_int = 2;
/// `WebKitLoadEvent::FINISHED`.
pub(super) const LOAD_FINISHED: c_int = 3;

/// `WebKitPolicyDecisionType::NAVIGATION_ACTION`.
pub(super) const POLICY_DECISION_NAVIGATION_ACTION: c_int = 0;
/// `WebKitPolicyDecisionType::NEW_WINDOW_ACTION`.
pub(super) const POLICY_DECISION_NEW_WINDOW_ACTION: c_int = 1;
/// `WebKitPolicyDecisionType::RESPONSE`.
pub(super) const POLICY_DECISION_RESPONSE: c_int = 2;

/// `WebKitNavigationType::LINK_CLICKED`.
pub(super) const NAV_TYPE_LINK_CLICKED: c_int = 0;
/// `WebKitNavigationType::RELOAD`.
pub(super) const NAV_TYPE_RELOAD: c_int = 3;

/// `WebKitUserContentInjectedFrames::ALL_FRAMES`.
pub(super) const INJECT_ALL_FRAMES: c_int = 0;
/// `WebKitUserContentInjectedFrames::TOP_FRAME`.
pub(super) const INJECT_TOP_FRAME: c_int = 1;
/// `WebKitUserScriptInjectionTime::AT_DOCUMENT_START`.
pub(super) const INJECT_AT_DOCUMENT_START: c_int = 0;

/// Errors returned when probing or creating [`super::LinuxWebView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A required shared library, symbol, or X11/XWayland display is unavailable.
    Unavailable(String),
    /// Runtime initialization or widget/context creation failed after loading symbols.
    InitFailed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "Linux WebKitGTK backend unavailable: {msg}"),
            Self::InitFailed(msg) => write!(f, "Linux WebKitGTK initialization failed: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// Opaque pointer to a GLib/GTK/WebKit/X11 object.
pub(super) type OpaquePtr = *mut c_void;
/// `GDestroyNotify` callback signature (`void (*)(gpointer data)`).
pub(super) type GDestroyNotify = Option<extern "C" fn(OpaquePtr)>;
/// `GClosureNotify` callback signature (`void (*)(gpointer data, GClosure *closure)`).
pub(super) type GClosureNotify = Option<extern "C" fn(OpaquePtr, OpaquePtr)>;
/// `GAsyncReadyCallback` signature.
pub(super) type GAsyncReadyCallback = extern "C" fn(OpaquePtr, OpaquePtr, OpaquePtr);
/// `WebKitURISchemeRequestCallback` signature.
pub(super) type UriSchemeCallback = extern "C" fn(OpaquePtr, OpaquePtr);
/// `GSourceFunc` callback signature.
pub(super) type GSourceFunc = extern "C" fn(OpaquePtr) -> c_int;

/// `GdkRGBA` layout matching `gdk/gdkrgba.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct GdkRgba {
    pub(super) red: f64,
    pub(super) green: f64,
    pub(super) blue: f64,
    pub(super) alpha: f64,
}

impl GdkRgba {
    /// Converts 8-bit sRGB channels to normalized `[0.0, 1.0]` `GdkRGBA` components.
    pub(super) fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            red: f64::from(r) / 255.0,
            green: f64::from(g) / 255.0,
            blue: f64::from(b) / 255.0,
            alpha: f64::from(a) / 255.0,
        }
    }
}

/// `GError` layout matching `glib/gerror.h`.
#[repr(C)]
pub(super) struct GError {
    _domain: u32,
    _code: c_int,
    pub(super) message: *mut c_char,
}

/// `GValue` layout matching `gobject/gvalue.h`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct GValue {
    pub(super) g_type: usize,
    pub(super) data: [u64; 2],
}

impl GValue {
    /// Returns a zero-initialized `GValue` ready for `g_value_init`.
    pub(super) const fn zeroed() -> Self {
        Self {
            g_type: 0,
            data: [0; 2],
        }
    }
}

#[link(name = "dl")]
// SAFETY: Declarations match POSIX `dlfcn.h` (`dlopen`, `dlsym`, `dlerror`) from `libdl`/glibc.
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

static DL_LOCK: Mutex<()> = Mutex::new(());

fn last_dlerror(_guard: &MutexGuard<'_, ()>) -> String {
    // SAFETY: Caller holds `DL_LOCK` via `_guard`; `dlerror` returns null or a NUL-terminated string.
    let ptr = unsafe { dlerror() };
    if ptr.is_null() {
        "unknown dynamic loader error".to_owned()
    } else {
        // SAFETY: `ptr` is non-null and valid until the next `dl*` call while `DL_LOCK` is held.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

fn open_library_locked(guard: &MutexGuard<'_, ()>, soname: &str) -> Result<*mut c_void, Error> {
    let c_name = to_cstring(soname)
        .map_err(|()| Error::Unavailable(format!("library name contains NUL: {soname:?}")))?;
    // SAFETY: `c_name` is a valid NUL-terminated string; caller holds `DL_LOCK`.
    let handle = unsafe { dlopen(c_name.as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
    if handle.is_null() {
        Err(Error::Unavailable(format!(
            "failed to load {soname}: {}",
            last_dlerror(guard)
        )))
    } else {
        Ok(handle)
    }
}

fn load_symbol_locked(
    guard: &MutexGuard<'_, ()>,
    handle: *mut c_void,
    soname: &str,
    symbol: &str,
) -> Result<*mut c_void, Error> {
    let c_sym = to_cstring(symbol)
        .map_err(|()| Error::Unavailable(format!("symbol name contains NUL: {symbol:?}")))?;
    // SAFETY: `handle` is a live `dlopen` handle and `c_sym` is NUL-terminated; `DL_LOCK` is held.
    let ptr = unsafe { dlsym(handle, c_sym.as_ptr()) };
    if ptr.is_null() {
        Err(Error::Unavailable(format!(
            "missing symbol {symbol} in {soname}: {}",
            last_dlerror(guard)
        )))
    } else {
        Ok(ptr)
    }
}

/// Attempts to open `soname` via `dlopen` without initializing GTK or closing the handle.
pub fn probe_library(soname: &str) -> Result<(), Error> {
    let guard = DL_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    open_library_locked(&guard, soname).map(|_| ())
}

/// Attempts to resolve `symbol` inside `soname` without initializing GTK.
#[cfg(test)]
pub(super) fn probe_symbol(soname: &str, symbol: &str) -> Result<(), Error> {
    let guard = DL_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let handle = open_library_locked(&guard, soname)?;
    load_symbol_locked(&guard, handle, soname, symbol).map(|_| ())
}

/// Resolves and returns the raw symbol address inside `soname` for headless unit tests.
#[cfg(test)]
pub(super) fn load_test_symbol(soname: &str, symbol: &str) -> Result<OpaquePtr, Error> {
    let guard = DL_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let handle = open_library_locked(&guard, soname)?;
    load_symbol_locked(&guard, handle, soname, symbol)
}

macro_rules! sym_name {
    ($name:ident) => {
        stringify!($name)
    };
    ($name:ident, $sym:literal) => {
        $sym
    };
}

macro_rules! define_api {
    (
        libs: { $($lib_key:ident => $soname:expr),* $(,)? }
        fns: { $($lib:ident :: $name:ident $(= $sym:literal)? ($($arg:ty),* $(,)?) $(-> $ret:ty)?);* $(;)? }
    ) => {
        /// Dynamically resolved `WebKitGTK` 4.1, `GTK` 3, `GLib`, `GObject`, `GIO`,
        /// `libsoup` 3, `JSC`, and `X11` function pointers.
        pub(super) struct WebKitApi {
            $(
                // SAFETY: Each field stores an exact ABI-matched C function pointer resolved by `dlsym`.
                pub(super) $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,
            )*
        }

        fn load_api_uncached() -> Result<WebKitApi, Error> {
            let guard = DL_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            $(
                let $lib_key = open_library_locked(&guard, $soname)?;
            )*
            $(
                let raw = load_symbol_locked(&guard, $lib, stringify!($lib), sym_name!($name $(, $sym)?))?;
                // SAFETY: `raw` is a non-null function pointer resolved from the defining SONAME
                // whose signature matches the `WebKitGTK` 4.1 / `GTK` 3 / `GLib` C ABI.
                let $name = unsafe {
                    core::mem::transmute_copy::<
                        *mut c_void,
                        // SAFETY: Target type is the matching C function pointer signature.
                        unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                    >(&raw)
                };
            )*
            Ok(WebKitApi { $($name),* })
        }
    };
}

define_api! {
    libs: {
        wk => SONAME_WEBKIT,
        jsc => SONAME_JSC,
        gtk => SONAME_GTK,
        gdk => SONAME_GDK,
        glib => SONAME_GLIB,
        gobj => SONAME_GOBJECT,
        gio => SONAME_GIO,
        soup => SONAME_SOUP,
        x11 => SONAME_X11,
    }
    fns: {
        wk::webkit_web_view_get_type() -> usize;
        wk::webkit_web_view_load_uri(OpaquePtr, *const c_char);
        wk::webkit_web_view_load_html(OpaquePtr, *const c_char, *const c_char);
        wk::webkit_web_view_reload(OpaquePtr);
        wk::webkit_web_view_stop_loading(OpaquePtr);
        wk::webkit_web_view_execute_editing_command(OpaquePtr, *const c_char);
        wk::webkit_web_view_go_back(OpaquePtr);
        wk::webkit_web_view_go_forward(OpaquePtr);
        wk::webkit_web_view_can_go_back(OpaquePtr) -> c_int;
        wk::webkit_web_view_can_go_forward(OpaquePtr) -> c_int;
        wk::webkit_web_view_is_loading(OpaquePtr) -> c_int;
        wk::webkit_web_view_get_uri(OpaquePtr) -> *const c_char;
        wk::webkit_web_view_get_title(OpaquePtr) -> *const c_char;
        wk::webkit_web_view_get_estimated_load_progress(OpaquePtr) -> f64;
        wk::webkit_web_view_set_background_color(OpaquePtr, *const GdkRgba);
        wk::webkit_web_view_evaluate_javascript(
            OpaquePtr, *const c_char, isize, *const c_char, *const c_char,
            OpaquePtr, GAsyncReadyCallback, OpaquePtr,
        );
        wk::webkit_web_view_evaluate_javascript_finish(OpaquePtr, OpaquePtr, *mut *mut GError) -> OpaquePtr;
        wk::webkit_web_view_get_settings(OpaquePtr) -> OpaquePtr;
        wk::webkit_settings_new() -> OpaquePtr;
        wk::webkit_settings_set_enable_javascript(OpaquePtr, c_int);
        wk::webkit_settings_set_enable_developer_extras(OpaquePtr, c_int);
        wk::webkit_settings_set_javascript_can_open_windows_automatically(OpaquePtr, c_int);
        wk::webkit_settings_set_javascript_can_access_clipboard(OpaquePtr, c_int);
        wk::webkit_settings_set_enable_media_stream(OpaquePtr, c_int);
        wk::webkit_settings_set_allow_file_access_from_file_urls(OpaquePtr, c_int);
        wk::webkit_settings_set_allow_universal_access_from_file_urls(OpaquePtr, c_int);
        wk::webkit_settings_set_enable_hyperlink_auditing(OpaquePtr, c_int);
        wk::webkit_settings_set_enable_write_console_messages_to_stdout(OpaquePtr, c_int);
        wk::webkit_settings_set_enable_back_forward_navigation_gestures(OpaquePtr, c_int);
        wk::webkit_web_context_new_with_website_data_manager(OpaquePtr) -> OpaquePtr;
        wk::webkit_web_context_register_uri_scheme(
            OpaquePtr, *const c_char, UriSchemeCallback, OpaquePtr, GDestroyNotify,
        );
        wk::webkit_web_context_get_security_manager(OpaquePtr) -> OpaquePtr;
        wk::webkit_web_context_set_sandbox_enabled(OpaquePtr, c_int);
        wk::webkit_web_context_set_automation_allowed(OpaquePtr, c_int);
        wk::webkit_security_manager_register_uri_scheme_as_secure(OpaquePtr, *const c_char);
        wk::webkit_security_manager_register_uri_scheme_as_cors_enabled(OpaquePtr, *const c_char);
        wk::webkit_website_data_manager_get_type() -> usize;
        wk::webkit_user_content_manager_new() -> OpaquePtr;
        wk::webkit_user_content_manager_add_script(OpaquePtr, OpaquePtr);
        wk::webkit_user_content_manager_register_script_message_handler(OpaquePtr, *const c_char) -> c_int;
        wk::webkit_user_content_manager_unregister_script_message_handler(OpaquePtr, *const c_char);
        wk::webkit_user_content_manager_register_script_message_handler_in_world(
            OpaquePtr, *const c_char, *const c_char,
        ) -> c_int;
        wk::webkit_user_content_manager_unregister_script_message_handler_in_world(
            OpaquePtr, *const c_char, *const c_char,
        );
        wk::webkit_user_script_new(
            *const c_char, c_int, c_int, *const *const c_char, *const *const c_char,
        ) -> OpaquePtr;
        wk::webkit_user_script_new_for_world(
            *const c_char, c_int, c_int, *const c_char, *const *const c_char, *const *const c_char,
        ) -> OpaquePtr;
        wk::webkit_user_script_unref(OpaquePtr);
        wk::webkit_javascript_result_get_js_value(OpaquePtr) -> OpaquePtr;
        wk::webkit_policy_decision_use(OpaquePtr);
        wk::webkit_policy_decision_ignore(OpaquePtr);
        wk::webkit_policy_decision_download(OpaquePtr);
        wk::webkit_navigation_policy_decision_get_navigation_action(OpaquePtr) -> OpaquePtr;
        wk::webkit_navigation_action_get_request(OpaquePtr) -> OpaquePtr;
        wk::webkit_navigation_action_get_frame_name(OpaquePtr) -> *const c_char;
        wk::webkit_navigation_action_get_navigation_type(OpaquePtr) -> c_int;
        wk::webkit_navigation_action_is_user_gesture(OpaquePtr) -> c_int;
        wk::webkit_navigation_action_is_redirect(OpaquePtr) -> c_int;
        wk::webkit_response_policy_decision_get_response(OpaquePtr) -> OpaquePtr;
        wk::webkit_response_policy_decision_is_mime_type_supported(OpaquePtr) -> c_int;
        wk::webkit_uri_request_get_uri(OpaquePtr) -> *const c_char;
        wk::webkit_uri_response_get_mime_type(OpaquePtr) -> *const c_char;
        wk::webkit_uri_response_get_http_headers(OpaquePtr) -> OpaquePtr;
        wk::webkit_uri_scheme_request_get_uri(OpaquePtr) -> *const c_char;
        wk::webkit_uri_scheme_request_get_http_headers(OpaquePtr) -> OpaquePtr;
        wk::webkit_uri_scheme_request_finish_with_response(OpaquePtr, OpaquePtr);
        wk::webkit_uri_scheme_request_finish_error(OpaquePtr, *const GError);
        wk::webkit_uri_scheme_response_new(OpaquePtr, i64) -> OpaquePtr;
        wk::webkit_uri_scheme_response_set_status(OpaquePtr, c_uint, *const c_char);
        wk::webkit_uri_scheme_response_set_content_type(OpaquePtr, *const c_char);
        wk::webkit_uri_scheme_response_set_http_headers(OpaquePtr, OpaquePtr);
        wk::webkit_permission_request_allow(OpaquePtr);
        wk::webkit_permission_request_deny(OpaquePtr);
        wk::webkit_user_media_permission_is_for_audio_device(OpaquePtr) -> c_int;
        wk::webkit_user_media_permission_is_for_video_device(OpaquePtr) -> c_int;
        wk::webkit_user_media_permission_is_for_display_device(OpaquePtr) -> c_int;
        wk::webkit_script_dialog_close(OpaquePtr);
        wk::webkit_download_get_response(OpaquePtr) -> OpaquePtr;
        wk::webkit_download_set_allow_overwrite(OpaquePtr, c_int);
        wk::webkit_download_set_destination(OpaquePtr, *const c_char);
        wk::webkit_download_cancel(OpaquePtr);
        wk::webkit_network_error_quark() -> u32;

        jsc::jsc_value_is_string(OpaquePtr) -> c_int;
        jsc::jsc_value_is_number(OpaquePtr) -> c_int;
        jsc::jsc_value_is_undefined(OpaquePtr) -> c_int;
        jsc::jsc_value_is_null(OpaquePtr) -> c_int;
        jsc::jsc_value_to_double(OpaquePtr) -> f64;
        jsc::jsc_value_to_string_as_bytes(OpaquePtr) -> OpaquePtr;
        jsc::jsc_value_to_json(OpaquePtr, c_uint) -> *mut c_char;
        jsc::jsc_value_object_get_property(OpaquePtr, *const c_char) -> OpaquePtr;
        jsc::jsc_value_get_context(OpaquePtr) -> OpaquePtr;
        jsc::jsc_context_get_exception(OpaquePtr) -> OpaquePtr;
        jsc::jsc_context_clear_exception(OpaquePtr);
        jsc::jsc_exception_get_message(OpaquePtr) -> *const c_char;

        gtk::gtk_init_check(*mut c_int, *mut *mut *mut c_char) -> c_int;
        gtk::gtk_window_new(c_int) -> OpaquePtr;
        gtk::gtk_window_set_decorated(OpaquePtr, c_int);
        gtk::gtk_window_set_skip_taskbar_hint(OpaquePtr, c_int);
        gtk::gtk_window_set_skip_pager_hint(OpaquePtr, c_int);
        gtk::gtk_window_set_default_size(OpaquePtr, c_int, c_int);
        gtk::gtk_window_resize(OpaquePtr, c_int, c_int);
        gtk::gtk_container_add(OpaquePtr, OpaquePtr);
        gtk::gtk_widget_realize(OpaquePtr);
        gtk::gtk_widget_get_window(OpaquePtr) -> OpaquePtr;
        gtk::gtk_widget_set_size_request(OpaquePtr, c_int, c_int);
        gtk::gtk_widget_show_all(OpaquePtr);
        gtk::gtk_widget_hide(OpaquePtr);
        gtk::gtk_widget_destroy(OpaquePtr);
        gtk::gtk_file_chooser_native_new(
            *const c_char, OpaquePtr, c_int, *const c_char, *const c_char,
        ) -> OpaquePtr;
        gtk::gtk_file_chooser_set_current_name(OpaquePtr, *const c_char);
        gtk::gtk_file_chooser_set_current_folder(OpaquePtr, *const c_char) -> c_int;
        gtk::gtk_file_chooser_set_do_overwrite_confirmation(OpaquePtr, c_int);
        gtk::gtk_file_chooser_get_filename(OpaquePtr) -> *mut c_char;
        gtk::gtk_native_dialog_run(OpaquePtr) -> c_int;
        gtk::gtk_native_dialog_destroy(OpaquePtr);

        gdk::gdk_set_allowed_backends(*const c_char);
        gdk::gdk_display_get_default() -> OpaquePtr;
        gdk::gdk_x11_display_get_type() -> usize;
        gdk::gdk_x11_display_get_xdisplay(OpaquePtr) -> OpaquePtr;
        gdk::gdk_x11_window_get_xid(OpaquePtr) -> c_ulong;
        gdk::gdk_x11_display_error_trap_push(OpaquePtr);
        gdk::gdk_x11_display_error_trap_pop(OpaquePtr) -> c_int;
        gdk::gdk_x11_display_error_trap_pop_ignored(OpaquePtr);
        gdk::gdk_window_move_resize(OpaquePtr, c_int, c_int, c_int, c_int);
        gdk::gdk_window_is_destroyed(OpaquePtr) -> c_int;

        glib::g_main_context_iteration(OpaquePtr, c_int) -> c_int;
        glib::g_malloc(usize) -> OpaquePtr;
        glib::g_free(OpaquePtr);
        glib::g_bytes_new_take(OpaquePtr, usize) -> OpaquePtr;
        glib::g_bytes_get_data(OpaquePtr, *mut usize) -> *const c_void;
        glib::g_bytes_unref(OpaquePtr);
        glib::g_error_new_literal(u32, c_int, *const c_char) -> *mut GError;
        glib::g_error_free(*mut GError);
        glib::g_idle_add_full(c_int, GSourceFunc, OpaquePtr, GDestroyNotify) -> c_uint;
        glib::g_source_remove(c_uint) -> c_int;

        gobj::g_object_new_with_properties(
            usize, c_uint, *const *const c_char, *const GValue,
        ) -> OpaquePtr;
        gobj::g_object_ref(OpaquePtr) -> OpaquePtr;
        gobj::g_object_ref_sink(OpaquePtr) -> OpaquePtr;
        gobj::g_object_unref(OpaquePtr);
        gobj::g_signal_connect_data(
            OpaquePtr, *const c_char, OpaquePtr, OpaquePtr, GClosureNotify, c_int,
        ) -> c_ulong;
        gobj::g_signal_handler_disconnect(OpaquePtr, c_ulong);
        gobj::g_signal_handler_is_connected(OpaquePtr, c_ulong) -> c_int;
        gobj::g_type_name(usize) -> *const c_char;
        gobj::g_type_check_instance_is_a(OpaquePtr, usize) -> c_int;
        gobj::g_value_init(*mut GValue, usize) -> *mut GValue;
        gobj::g_value_unset(*mut GValue);
        gobj::g_value_set_object(*mut GValue, OpaquePtr);
        gobj::g_value_set_string(*mut GValue, *const c_char);

        gio::g_memory_input_stream_new_from_bytes(OpaquePtr) -> OpaquePtr;
        gio::g_unix_input_stream_new(c_int, c_int) -> OpaquePtr;
        gio::g_cancellable_new() -> OpaquePtr;
        gio::g_cancellable_cancel(OpaquePtr);

        soup::soup_message_headers_new(c_int) -> OpaquePtr;
        soup::soup_message_headers_append(OpaquePtr, *const c_char, *const c_char);
        soup::soup_message_headers_get_one(OpaquePtr, *const c_char) -> *const c_char;

        x11::x_open_display = "XOpenDisplay"(*const c_char) -> OpaquePtr;
        x11::x_close_display = "XCloseDisplay"(OpaquePtr) -> c_int;
        x11::x_reparent_window = "XReparentWindow"(OpaquePtr, c_ulong, c_ulong, c_int, c_int) -> c_int;
        x11::x_move_resize_window = "XMoveResizeWindow"(OpaquePtr, c_ulong, c_int, c_int, c_uint, c_uint) -> c_int;
        x11::x_flush = "XFlush"(OpaquePtr) -> c_int;
        x11::x_set_input_focus = "XSetInputFocus"(OpaquePtr, c_ulong, c_int, c_ulong) -> c_int;
        gdk::gdk_event_get_time(OpaquePtr) -> c_uint;
    }
}

/// Loads and caches the runtime `WebKitGTK` 4.1 symbol table without initializing GTK.
pub(super) fn load_api() -> Result<&'static WebKitApi, Error> {
    static API: OnceLock<Result<WebKitApi, Error>> = OnceLock::new();
    match API.get_or_init(load_api_uncached) {
        Ok(api) => Ok(api),
        Err(err) => Err(err.clone()),
    }
}

/// Converts a Rust string to a [`CString`], rejecting embedded NUL bytes.
pub(super) fn to_cstring(value: &str) -> Result<CString, ()> {
    CString::new(value).map_err(|_| ())
}

/// Converts a Unix filesystem [`Path`] to a [`CString`] using raw bytes without UTF-8 loss,
/// rejecting embedded NUL bytes.
pub(super) fn path_to_cstring(path: &Path) -> Result<CString, ()> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| ())
}

/// Runs `f` inside `catch_unwind` so panics never unwind across a C callback boundary.
pub(super) fn guarded<R>(default: R, f: impl FnOnce() -> R) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(default)
}

/// `GDestroyNotify` callback reclaiming a `Box<T>` created via `Box::into_raw`.
pub(super) extern "C" fn drop_box<T>(ptr: OpaquePtr) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated with `Box::into_raw` for `T` and passed to GLib
        // with `drop_box::<T>` as its single-invocation destroy notifier.
        guarded((), || drop(unsafe { Box::from_raw(ptr.cast::<T>()) }));
    }
}

/// `GClosureNotify` callback reclaiming a `Box<T>` created via `Box::into_raw`.
pub(super) extern "C" fn drop_box_closure<T>(ptr: OpaquePtr, _closure: OpaquePtr) {
    drop_box::<T>(ptr);
}

/// Copies a nullable borrowed C string into a UTF-8 `String` (lossy on invalid bytes).
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string for this call.
// SAFETY: Caller guarantees `ptr` is null or a valid NUL-terminated C string.
pub(super) unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per caller contract.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Copies a nullable borrowed C string into `Option<String>`, returning `None` for null.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string for this call.
// SAFETY: Caller guarantees `ptr` is null or a valid NUL-terminated C string.
pub(super) unsafe fn cstr_to_opt_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per caller contract.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    Some(cstr.to_string_lossy().into_owned())
}

/// Copies a nullable GLib-owned C string and frees it via `g_free`.
///
/// # Safety
/// `ptr` must be null or a GLib-allocated NUL-terminated string owned by the caller.
// SAFETY: Caller guarantees `ptr` is null or a GLib-allocated NUL-terminated string.
pub(super) unsafe fn take_gstring(api: &WebKitApi, ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per caller contract.
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: `ptr` was allocated by GLib and is freed once here.
    unsafe { (api.g_free)(ptr.cast()) };
    text
}

/// Copies a nullable GLib-owned filename into a [`PathBuf`] without UTF-8 loss and frees it.
///
/// # Safety
/// `ptr` must be null or a GLib-allocated NUL-terminated byte string owned by the caller.
// SAFETY: Caller guarantees `ptr` is null or a GLib-allocated NUL-terminated byte string.
pub(super) unsafe fn take_gpath(api: &WebKitApi, ptr: *mut c_char) -> Option<PathBuf> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per caller contract.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes().to_vec();
    // SAFETY: `ptr` was allocated by GLib and is freed once here.
    unsafe { (api.g_free)(ptr.cast()) };
    (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes)))
}

/// Returns the runtime `GType` name of a nullable `GTypeInstance` pointer.
///
/// # Safety
/// `instance` must be null or a live `GTypeInstance` whose `g_class` pointer is valid.
// SAFETY: Caller guarantees `instance` is null or a live `GTypeInstance`.
pub(super) unsafe fn g_type_name_of(api: &WebKitApi, instance: OpaquePtr) -> String {
    if instance.is_null() {
        return String::new();
    }
    // SAFETY: The first word of `GTypeInstance` is `GTypeClass*`, whose first word is `GType`.
    let g_class = unsafe { *instance.cast::<*const usize>() };
    if g_class.is_null() {
        return String::new();
    }
    // SAFETY: `g_class` is non-null and points to a `GTypeClass` with leading `GType`.
    let g_type = unsafe { *g_class };
    // SAFETY: `g_type_name` accepts any `GType` and returns null or a static C string.
    let name = unsafe { (api.g_type_name)(g_type) };
    // SAFETY: `name` is null or a static NUL-terminated C string from GObject.
    unsafe { cstr_to_string(name) }
}

/// Connects a GObject signal with an owned `Box<T>` user-data payload freed by `drop_box_closure::<T>`.
///
/// # Safety
/// `instance` must be a live `GObject` and `cb` must match `signal`'s C signature with `user_data` as `T*`.
// SAFETY: Caller guarantees `instance` is live and `cb` matches `signal`'s signature.
pub(super) unsafe fn connect_signal<T>(
    api: &WebKitApi,
    instance: OpaquePtr,
    signal: &str,
    cb: OpaquePtr,
    data: T,
) -> Option<c_ulong> {
    let c_sig = to_cstring(signal).ok()?;
    let raw = Box::into_raw(Box::new(data)).cast::<c_void>();
    // SAFETY: `instance` is live, `c_sig` is NUL-terminated, and GLib calls the 2-arg
    // `GClosureNotify` (`drop_box_closure::<T>`) once on disconnect or finalize.
    let id = unsafe {
        (api.g_signal_connect_data)(
            instance,
            c_sig.as_ptr(),
            cb,
            raw,
            Some(drop_box_closure::<T>),
            0,
        )
    };
    if id == 0 {
        drop_box::<T>(raw);
        None
    } else {
        Some(id)
    }
}

/// Constructs a `GObject` via `g_object_new_with_properties` using object-typed properties.
///
/// # Safety
/// `g_type` must be a valid `GObject` type and each `(name, obj)` must match a construct/writable object property.
// SAFETY: Caller guarantees `g_type` and every object property pointer are valid.
pub(super) unsafe fn new_gobject_with_objects(
    api: &WebKitApi,
    g_type: usize,
    props: &[(&CStr, OpaquePtr)],
) -> OpaquePtr {
    let names: Vec<*const c_char> = props.iter().map(|(n, _)| n.as_ptr()).collect();
    let mut values = vec![GValue::zeroed(); props.len()];
    for (val, &(_, obj)) in values.iter_mut().zip(props.iter()) {
        // SAFETY: `val` is zero-initialized `GValue` on the heap; `obj` is a valid `GObject*`.
        unsafe {
            (api.g_value_init)(val, G_TYPE_OBJECT);
            (api.g_value_set_object)(val, obj);
        }
    }
    let count = c_uint::try_from(props.len()).unwrap_or(0);
    // SAFETY: `names` and `values` share length `count` and stay live across the synchronous call.
    let out = unsafe {
        (api.g_object_new_with_properties)(g_type, count, names.as_ptr(), values.as_ptr())
    };
    for val in &mut values {
        // SAFETY: Each `val` was initialized via `g_value_init` above.
        unsafe { (api.g_value_unset)(val) };
    }
    out
}

/// Constructs a `GObject` via `g_object_new_with_properties` using string-typed properties.
///
/// # Safety
/// `g_type` must be a valid `GObject` type and each `(name, val)` must match a string property.
// SAFETY: Caller guarantees `g_type` and property names are valid.
pub(super) unsafe fn new_gobject_with_strings(
    api: &WebKitApi,
    g_type: usize,
    props: &[(&CStr, &CStr)],
) -> OpaquePtr {
    let names: Vec<*const c_char> = props.iter().map(|(n, _)| n.as_ptr()).collect();
    let mut values = vec![GValue::zeroed(); props.len()];
    for (val, &(_, text)) in values.iter_mut().zip(props.iter()) {
        // SAFETY: `val` is zero-initialized `GValue`; `text` is NUL-terminated.
        unsafe {
            (api.g_value_init)(val, G_TYPE_STRING);
            (api.g_value_set_string)(val, text.as_ptr());
        }
    }
    let count = c_uint::try_from(props.len()).unwrap_or(0);
    // SAFETY: `names` and `values` share length `count` and stay live across the synchronous call.
    let out = unsafe {
        (api.g_object_new_with_properties)(g_type, count, names.as_ptr(), values.as_ptr())
    };
    for val in &mut values {
        // SAFETY: Each `val` was initialized via `g_value_init` above.
        unsafe { (api.g_value_unset)(val) };
    }
    out
}
