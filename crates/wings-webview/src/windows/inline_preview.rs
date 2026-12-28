//! Ephemeral WebView2 environment/controller creation (InPrivate profile +
//! unique temporary user-data folder) and download denial helpers for inline
//! preview webviews.

use std::path::PathBuf;
use std::rc::Rc;

use ::windows::Win32::Foundation::{LPARAM, WPARAM};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use ::windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN, WM_SYSKEYDOWN};
use ::windows_core::{Interface, PCWSTR};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2AcceleratorKeyPressedEventArgs,
    ICoreWebView2DownloadStartingEventArgs, ICoreWebView2Environment, ICoreWebView2Environment10,
    ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
};

use super::{Shared, dialogs, env, guarded, handlers};
use crate::events::{BrowserEvent, MediaPlayback};

/// Allocates a unique per-instance temporary WebView2 user-data folder path
/// removed when [`super::WebView2`] is dropped.
pub(super) fn ephemeral_user_data_folder() -> PathBuf {
    std::env::temp_dir()
        .join("hermes-wings-ephemeral")
        .join(format!("wv-{}", uuid::Uuid::new_v4()))
}

/// Suppresses and cancels a `DownloadStarting` event on an inline preview slot.
pub(super) fn cancel_inline_download(args: &ICoreWebView2DownloadStartingEventArgs) {
    // SAFETY: `args` is live during `DownloadStarting` on the STA UI thread.
    unsafe {
        let _ = args.SetHandled(true);
        let _ = args.SetCancel(true);
    }
}

const VK_F12: u32 = 0x7B;

/// Applies "Disable F12 DevTools" and forwards Wings-reserved `Ctrl+<key>` accelerator chords to the parent GPUI `HWND`.
pub(super) fn on_accelerator_key(
    shared: &Shared,
    args: &ICoreWebView2AcceleratorKeyPressedEventArgs,
) {
    // SAFETY: `args` is live during `AcceleratorKeyPressed`; `GetKeyState` queries the thread queue.
    let (kind, vk, lparam, ctrl, alt, shift) = unsafe {
        let (mut kind, mut vk, mut lparam) = (Default::default(), 0u32, 0i32);
        if args.KeyEventKind(&mut kind).is_err() || args.VirtualKey(&mut vk).is_err() {
            return;
        }
        let _ = args.KeyEventLParam(&mut lparam);
        (
            kind,
            vk,
            lparam,
            GetKeyState(i32::from(VK_CONTROL.0)) < 0,
            GetKeyState(i32::from(VK_MENU.0)) < 0,
            GetKeyState(i32::from(VK_SHIFT.0)) < 0,
        )
    };
    let is_down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
        || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
    if is_down && vk == VK_F12 && crate::policy::f12_blocked() {
        // SAFETY: `args` is live during `AcceleratorKeyPressed` on the STA UI thread.
        let _ = unsafe { args.SetHandled(true) };
        return;
    }
    let forward = crate::accelerators::forwards(vk, ctrl, alt, shift)
        .unwrap_or_else(|| handlers::should_forward_accelerator(vk, ctrl, alt, shift));
    if !is_down || !forward {
        return;
    }
    let msg = if kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
        WM_SYSKEYDOWN
    } else {
        WM_KEYDOWN
    };
    // SAFETY: `args` is live; `parent_hwnd` is the owning GPUI window receiving `WM_KEYDOWN`.
    unsafe {
        let _ = args.SetHandled(true);
        let _ = PostMessageW(
            Some(shared.parent_hwnd),
            msg,
            WPARAM(vk as usize),
            LPARAM(lparam as isize),
        );
    }
}

fn report_init_failure(
    shared: &Shared,
    stage: &str,
    err: Option<&::windows_core::Error>,
    check_runtime: bool,
) {
    let detail = err.map(ToString::to_string);
    let code = err.map(|e| e.code().0);
    let reason = env::format_init_failure(stage, detail.as_deref());
    let runtime_missing =
        check_runtime && env::is_runtime_missing_failure(code, env::backend_available());
    shared.fail_pending_scripts(&reason);
    shared.emit(BrowserEvent::InitFailed {
        reason,
        runtime_missing,
    });
}

/// Starts asynchronous WebView2 creation with no `hermes-preview:` custom scheme
/// registration and an InPrivate controller profile backed by `user_data_folder`.
pub(super) fn start_ephemeral_environment(
    shared: Rc<Shared>,
    user_data_folder: PathBuf,
    media: MediaPlayback,
) -> Result<(), String> {
    std::fs::create_dir_all(&user_data_folder)
        .map_err(|err| format!("failed to create ephemeral WebView2 folder: {err}"))?;
    let wide_folder = dialogs::encode_wide(&user_data_folder.to_string_lossy())?;
    let options = CoreWebView2EnvironmentOptions::default();
    if let Some(switches) = media.browser_switches() {
        // SAFETY: `options` is not shared yet.
        unsafe { options.set_additional_browser_arguments(switches.to_owned()) };
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |error_code, env| {
            guarded(|| {
                if shared.closed.get() {
                    return;
                }
                if error_code.is_ok()
                    && let Some(env) = env
                {
                    create_ephemeral_controller(shared.clone(), env);
                } else {
                    report_init_failure(
                        &shared,
                        "WebView2 ephemeral environment creation failed",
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

fn create_ephemeral_controller(shared: Rc<Shared>, environment: ICoreWebView2Environment) {
    let child_hwnd = shared.child_hwnd.get();
    if shared.closed.get() || child_hwnd.is_invalid() {
        shared.fail_pending_scripts("webview closed");
        return;
    }
    let env_for_cb = environment.clone();
    let shared_for_err = shared.clone();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |error_code, controller| {
            guarded(|| {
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
                    "WebView2 ephemeral controller creation failed",
                    error_code.as_ref().err(),
                    false,
                );
            });
            Ok(())
        },
    ));
    let res = if let Ok(env10) = environment.cast::<ICoreWebView2Environment10>() {
        // SAFETY: `env10` is a live `ICoreWebView2Environment10` on the STA UI thread.
        let opts = unsafe { env10.CreateCoreWebView2ControllerOptions() };
        if let Ok(ctrl_opts) = opts {
            // SAFETY: `ctrl_opts` is uniquely owned and `child_hwnd`/`handler` are live on STA.
            unsafe {
                let _ = ctrl_opts.SetIsInPrivateModeEnabled(true);
                env10.CreateCoreWebView2ControllerWithOptions(child_hwnd, &ctrl_opts, &handler)
            }
        } else {
            // SAFETY: `environment` and `child_hwnd` are live on the STA UI thread.
            unsafe { environment.CreateCoreWebView2Controller(child_hwnd, &handler) }
        }
    } else {
        // SAFETY: `environment` and `child_hwnd` are live on the STA UI thread.
        unsafe { environment.CreateCoreWebView2Controller(child_hwnd, &handler) }
    };
    if let Err(err) = res {
        report_init_failure(
            &shared_for_err,
            "CreateCoreWebView2ControllerWithOptions failed",
            Some(&err),
            false,
        );
    }
}
