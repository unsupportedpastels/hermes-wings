//! WebView2 runtime availability, child `HWND` creation, partition paths, and async init.

use std::path::{Path, PathBuf};

use crate::policy;

/// Upper bound on queued lifecycle/navigation commands buffered before WebView2 is ready.
#[cfg(target_os = "windows")]
pub(super) const MAX_PENDING_COMMANDS: usize = 512;

/// Private message posted to the child host `HWND` to execute a deferred local file re-pin
/// after `NavigationStarting` cancels the page-initiated load.
#[cfg(target_os = "windows")]
pub(super) const WM_DEFERRED_FILE_LOAD: u32 =
    ::windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x201;

/// Private message posted to the child host `HWND` to display a deferred download save dialog
/// outside the `DownloadStarting` COM callback.
#[cfg(target_os = "windows")]
pub(super) const WM_DEFERRED_DOWNLOAD: u32 =
    ::windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x202;

/// Produces a collision-free, filesystem-safe folder name for `partition` using a short
/// sanitized ASCII prefix plus the deterministic RFC 9562 v8 [`policy::data_store_identifier`].
pub(super) fn sanitize_partition_dir(partition: &str) -> String {
    let prefix: String = partition
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(32)
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let id = policy::data_store_identifier(partition).to_ascii_lowercase();
    if prefix.is_empty() {
        format!("p-{id}")
    } else {
        format!("{prefix}-{id}")
    }
}

/// Computes `%LOCALAPPDATA%\hermes-wings\webview2\<sanitized>\` under `local_app_data`.
pub(super) fn user_data_folder_for(local_app_data: &Path, partition: &str) -> PathBuf {
    local_app_data
        .join("hermes-wings")
        .join("webview2")
        .join(sanitize_partition_dir(partition))
}

/// Wraps a document-start user script so it executes only in the top-level frame,
/// matching macOS `WKUserScript(forMainFrameOnly: true)`.
pub(super) fn wrap_main_frame_script(source: &str) -> String {
    format!(
        "(function(){{try{{if(window.top!==window)return;}}catch(_){{return;}}\n{source}\n}})();"
    )
}

/// Converts logical GPUI bounds and `scale` into physical `(x, y, width, height)` pixels.
/// Uses endpoint rounding so adjacent panes never drift by 1 px at fractional DPI scales.
/// Returns `None` for non-finite or non-positive sizes/scales.
pub(super) fn physical_rect_for(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
) -> Option<(i32, i32, i32, i32)> {
    if ![x, y, w, h, scale].into_iter().all(f32::is_finite) || scale <= 0.0 || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    let scale = f64::from(scale);
    let left = (f64::from(x) * scale).round();
    let top = (f64::from(y) * scale).round();
    let right = ((f64::from(x) + f64::from(w)) * scale).round();
    let bottom = ((f64::from(y) + f64::from(h)) * scale).round();
    let clamp = |v: f64| v.clamp(f64::from(i32::MIN / 2), f64::from(i32::MAX / 2)) as i32;
    let (lx, ty, rx, by) = (clamp(left), clamp(top), clamp(right), clamp(bottom));
    let width = rx.saturating_sub(lx).max(1);
    let height = by.saturating_sub(ty).max(1);
    Some((lx, ty, width, height))
}

/// Returns `true` when the Evergreen/Fixed WebView2 Runtime is installed on this machine.
#[cfg(target_os = "windows")]
pub fn backend_available() -> bool {
    use ::windows_core::{PCWSTR, PWSTR};
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    use webview2_com::take_pwstr;

    let mut version = PWSTR::null();
    // SAFETY: `version` is a valid out-pointer; `PCWSTR::null()` queries the installed runtime.
    let ok = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) };
    if ok.is_err() {
        return false;
    }
    !take_pwstr(version).trim().is_empty()
}

/// Extracts the parent Win32 `HWND` from `window` via `raw-window-handle`.
#[cfg(target_os = "windows")]
pub(super) fn parent_hwnd_from_window(
    window: &gpui::Window,
) -> Result<::windows::Win32::Foundation::HWND, String> {
    use ::windows::Win32::Foundation::HWND;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window)
        .map_err(|err| format!("window handle unavailable: {err}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Ok(HWND(h.hwnd.get() as *mut core::ffi::c_void)),
        _ => Err("expected Win32 window handle for WebView2".to_owned()),
    }
}

/// Creates an initially hidden `WS_CHILD | WS_CLIPCHILDREN` host `HWND` under `parent`.
#[cfg(target_os = "windows")]
pub(super) fn create_child_host_hwnd(
    parent: ::windows::Win32::Foundation::HWND,
) -> Result<::windows::Win32::Foundation::HWND, String> {
    use std::sync::OnceLock;

    use ::windows::Win32::Foundation::HINSTANCE;
    use ::windows::Win32::Graphics::Gdi::HBRUSH;
    use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, IDC_ARROW, LoadCursorW, RegisterClassW,
        WINDOW_EX_STYLE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    };
    use ::windows_core::w;

    static CLASS_READY: OnceLock<Result<(), String>> = OnceLock::new();
    let class_name = w!("HermesWingsWebView2Host");
    // SAFETY: `GetModuleHandleW(None)` returns the current executable's module handle.
    let hinst = unsafe { GetModuleHandleW(None) }
        .map(|h| HINSTANCE(h.0))
        .map_err(|err| format!("GetModuleHandleW failed: {err}"))?;

    let reg = CLASS_READY.get_or_init(|| {
        // SAFETY: Loads the standard system arrow cursor handle.
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(super::child_wnd_proc),
            hInstance: hinst,
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized with a `'static` class name and `extern "system"` proc.
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            Err(format!(
                "RegisterClassW failed: {}",
                ::windows_core::Error::from_thread()
            ))
        } else {
            Ok(())
        }
    });
    reg.clone()?;

    // SAFETY: `parent` is a valid Win32 `HWND` for this GPUI window on the STA UI thread;
    // `class_name` was registered above. `WS_VISIBLE` is omitted so the child starts hidden.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!(""),
            WS_CHILD | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|err| format!("CreateWindowExW failed: {err}"))
}

/// Shows or hides a page's host window. Windows leaves the keyboard with a hidden page, where
/// everything typed is lost, so the app's window takes it.
#[cfg(target_os = "windows")]
pub(crate) fn show_host(
    host: ::windows::Win32::Foundation::HWND,
    parent: ::windows::Win32::Foundation::HWND,
    show: bool,
) {
    use ::windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow};

    if !show {
        crate::native_window::keyboard_from(host, parent);
    }
    // SAFETY: `host` is a window of this thread, live as long as its page.
    let _ = unsafe { ShowWindow(host, if show { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
}

#[cfg(target_os = "windows")]
pub(super) fn resolve_user_data_folder(partition: &str) -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(std::env::temp_dir);
    user_data_folder_for(&base, partition)
}

#[cfg(target_os = "windows")]
fn build_environment_options()
-> webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2EnvironmentOptions {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2CustomSchemeRegistration;
    use webview2_com::{CoreWebView2CustomSchemeRegistration, CoreWebView2EnvironmentOptions};

    let scheme = CoreWebView2CustomSchemeRegistration::new(policy::PREVIEW_SCHEME.to_owned());
    // SAFETY: `scheme` is uniquely owned here and has not yet been passed to COM.
    unsafe {
        scheme.set_has_authority_component(true);
        scheme.set_treat_as_secure(true);
    }
    let scheme_iface: ICoreWebView2CustomSchemeRegistration = scheme.into();
    let opts = CoreWebView2EnvironmentOptions::default();
    // SAFETY: `opts` is uniquely owned here and has not yet been passed to COM.
    unsafe {
        opts.set_scheme_registrations(vec![Some(scheme_iface)]);
    }
    opts.into()
}

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)` reported when WebView2 runtime binaries are absent.
const HRESULT_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

/// Returns `true` when an async WebView2 environment failure indicates a missing runtime.
pub(super) fn is_runtime_missing_failure(hresult: Option<i32>, runtime_available: bool) -> bool {
    !runtime_available || hresult == Some(HRESULT_FILE_NOT_FOUND)
}

/// Formats a WebView2 initialization failure message with an optional COM/Win32 detail string.
pub(super) fn format_init_failure(stage: &str, detail: Option<&str>) -> String {
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(msg) => format!("{stage}: {msg}"),
        None => stage.to_owned(),
    }
}

#[cfg(target_os = "windows")]
fn report_init_failure(
    shared: &super::Shared,
    stage: &str,
    err: Option<&::windows_core::Error>,
    check_runtime: bool,
) {
    use crate::events::BrowserEvent;

    let detail = err.map(ToString::to_string);
    let code = err.map(|e| e.code().0);
    let reason = format_init_failure(stage, detail.as_deref());
    let runtime_missing = check_runtime && is_runtime_missing_failure(code, backend_available());
    shared.fail_pending_scripts(&reason);
    shared.emit(BrowserEvent::InitFailed {
        reason,
        runtime_missing,
    });
}

/// Starts asynchronous WebView2 environment and controller creation without blocking the UI loop.
#[cfg(target_os = "windows")]
pub(super) fn start_environment_creation(
    shared: std::rc::Rc<super::Shared>,
    user_data_folder: PathBuf,
) -> Result<(), String> {
    use ::windows_core::PCWSTR;
    use webview2_com::CreateCoreWebView2EnvironmentCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::CreateCoreWebView2EnvironmentWithOptions;

    std::fs::create_dir_all(&user_data_folder)
        .map_err(|err| format!("failed to create WebView2 data folder: {err}"))?;
    let wide_folder = super::dialogs::encode_wide(&user_data_folder.to_string_lossy())?;
    let options = build_environment_options();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |error_code, env| {
            super::guarded(|| {
                if shared.closed.get() {
                    return;
                }
                if error_code.is_ok()
                    && let Some(env) = env
                {
                    create_controller(shared.clone(), env);
                } else {
                    report_init_failure(
                        &shared,
                        "WebView2 environment creation failed",
                        error_code.as_ref().err(),
                        true,
                    );
                }
            });
            Ok(())
        }));
    // SAFETY: `wide_folder` is NUL-terminated UTF-16 live for the synchronous call; `options` and
    // `handler` are valid COM interface pointers on the STA UI thread.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR(wide_folder.as_ptr()),
            &options,
            &handler,
        )
    }
    .map_err(|err| format!("CreateCoreWebView2EnvironmentWithOptions failed: {err}"))
}

#[cfg(target_os = "windows")]
fn create_controller(
    shared: std::rc::Rc<super::Shared>,
    env: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment,
) {
    use webview2_com::CreateCoreWebView2ControllerCompletedHandler;

    let child_hwnd = shared.child_hwnd.get();
    if shared.closed.get() || child_hwnd.is_invalid() {
        shared.fail_pending_scripts("webview closed");
        return;
    }
    let env_for_cb = env.clone();
    let shared_for_err = shared.clone();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |error_code, controller| {
            super::guarded(|| {
                if let Some(controller) = controller {
                    if shared.closed.get() || shared.child_hwnd.get().is_invalid() {
                        // SAFETY: View was dropped before creation finished; close the controller.
                        let _ = unsafe { controller.Close() };
                        return;
                    }
                    if error_code.is_ok() {
                        shared.on_controller_ready(env_for_cb.clone(), controller);
                        return;
                    }
                }
                if shared.closed.get() {
                    return;
                }
                report_init_failure(
                    &shared,
                    "WebView2 controller creation failed",
                    error_code.as_ref().err(),
                    false,
                );
            });
            Ok(())
        },
    ));
    // SAFETY: `env` and `child_hwnd` are live on the STA UI thread while `shared.closed` is false.
    if let Err(err) = unsafe { env.CreateCoreWebView2Controller(child_hwnd, &handler) } {
        report_init_failure(
            &shared_for_err,
            "CreateCoreWebView2Controller failed",
            Some(&err),
            false,
        );
    }
}

/// Runs an editing verb on the focused field. `WebView2` has no editing method,
/// so the verb rides a synthetic key event as a Blink editor command.
#[cfg(target_os = "windows")]
pub(super) fn run_edit_command(
    webview: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2,
    command: crate::EditCommand,
) {
    use ::windows_core::{HSTRING, w};
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;

    let params = HSTRING::from(command.devtools_params());
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    let method = w!("Input.dispatchKeyEvent");
    // SAFETY: `webview` is live on the STA thread; both strings are NUL-terminated for the call.
    let _ = unsafe { webview.CallDevToolsProtocolMethod(method, &params, &done) };
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        format_init_failure, is_runtime_missing_failure, physical_rect_for, sanitize_partition_dir,
        user_data_folder_for, wrap_main_frame_script,
    };

    #[test]
    fn partition_dir_is_deterministic_safe_and_distinct() {
        let a = sanitize_partition_dir("persist:hermes-portal");
        let b = sanitize_partition_dir("persist_hermes-portal");
        assert_eq!(a, sanitize_partition_dir("persist:hermes-portal"));
        assert_ne!(a, b);
        for raw in ["", "///", "..\\CON:aux", "persist:hermes-preview-work"] {
            let s = sanitize_partition_dir(raw);
            assert!(!s.is_empty());
            assert!(
                s.bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
            );
            assert!(!s.contains(".."));
        }
        let path = user_data_folder_for(Path::new("/local"), "persist:hermes-portal");
        assert!(path.starts_with(Path::new("/local/hermes-wings/webview2")));
    }

    #[test]
    fn physical_rect_scales_and_rejects_invalid_inputs() {
        assert_eq!(
            physical_rect_for(10.0, 20.0, 100.0, 50.0, 1.5),
            Some((15, 30, 150, 75))
        );
        // Fractional rounding uses endpoint difference to avoid 1 px drift.
        assert_eq!(
            physical_rect_for(0.4, 0.4, 10.2, 10.2, 1.0),
            Some((0, 0, 11, 11))
        );
        assert_eq!(
            physical_rect_for(0.0, 0.0, 0.1, 0.1, 1.0),
            Some((0, 0, 1, 1))
        );
        for bad in [
            (0.0, 0.0, 0.0, 10.0, 1.0),
            (0.0, 0.0, 10.0, -1.0, 1.0),
            (0.0, 0.0, 10.0, 10.0, 0.0),
            (f32::NAN, 0.0, 10.0, 10.0, 1.0),
            (0.0, 0.0, f32::INFINITY, 10.0, 1.0),
        ] {
            assert_eq!(physical_rect_for(bad.0, bad.1, bad.2, bad.3, bad.4), None);
        }
    }

    #[test]
    fn wrap_main_frame_script_guards_top_window() {
        let wrapped = wrap_main_frame_script("window.__x = 1;");
        assert!(wrapped.contains("window.top!==window"));
        assert!(wrapped.contains("window.__x = 1;"));
    }

    #[test]
    fn init_failure_helpers_classify_missing_runtime_and_format_detail() {
        let not_found = 0x8007_0002_u32 as i32;
        let e_fail = 0x8000_4005_u32 as i32;
        assert!(is_runtime_missing_failure(Some(not_found), true));
        assert!(is_runtime_missing_failure(Some(e_fail), false));
        assert!(is_runtime_missing_failure(None, false));
        assert!(!is_runtime_missing_failure(Some(e_fail), true));
        assert!(!is_runtime_missing_failure(None, true));
        assert_eq!(format_init_failure("env failed", None), "env failed");
        assert_eq!(format_init_failure("env failed", Some("   ")), "env failed");
        assert_eq!(
            format_init_failure("env failed", Some(" 0x80070002 ")),
            "env failed: 0x80070002"
        );
    }
}
