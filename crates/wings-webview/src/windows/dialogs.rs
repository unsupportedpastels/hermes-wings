//! Windows `IFileSaveDialog` download chooser, `DownloadStarting` handler, and UTF-16 helpers.

#[cfg(target_os = "windows")]
use std::path::PathBuf;

/// Returns the filename component of a Windows or POSIX path/suggested download string.
pub(super) fn download_suggested_leaf(raw_path: &str) -> String {
    raw_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Encodes `value` as NUL-terminated UTF-16, rejecting embedded NUL code units.
#[cfg(target_os = "windows")]
pub(super) fn encode_wide(value: &str) -> Result<Vec<u16>, String> {
    crate::backend::encode_wide_nul(value)
}

#[cfg(target_os = "windows")]
thread_local! {
    static SAVE_DIALOG_OWNER: std::cell::Cell<Option<::windows::Win32::Foundation::HWND>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(target_os = "windows")]
fn with_dialog_owner<T>(
    owner: Option<::windows::Win32::Foundation::HWND>,
    f: impl FnOnce() -> T,
) -> T {
    struct OwnerGuard(Option<::windows::Win32::Foundation::HWND>);
    impl Drop for OwnerGuard {
        fn drop(&mut self) {
            SAVE_DIALOG_OWNER.set(self.0);
        }
    }
    let _guard = OwnerGuard(SAVE_DIALOG_OWNER.replace(owner));
    f()
}

#[cfg(target_os = "windows")]
fn owner_hwnd_for_dialog(
    parent_hwnd: ::windows::Win32::Foundation::HWND,
) -> Option<::windows::Win32::Foundation::HWND> {
    use ::windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindow};

    if parent_hwnd.is_invalid() {
        return None;
    }
    // SAFETY: `parent_hwnd` is the owning GPUI window handle on the STA UI thread.
    let root = unsafe { GetAncestor(parent_hwnd, GA_ROOT) };
    let candidate = if root.is_invalid() { parent_hwnd } else { root };
    // SAFETY: `IsWindow` safely checks whether `candidate` still refers to a live window.
    (!candidate.is_invalid() && unsafe { IsWindow(Some(candidate)) }.as_bool()).then_some(candidate)
}

/// Opens the native Windows Save dialog pre-populated from `plan`.
/// Returns `None` when the user cancels or dialog creation fails.
#[cfg(target_os = "windows")]
pub fn run_save_dialog(plan: &crate::policy::DownloadPlan) -> Option<PathBuf> {
    run_save_dialog_for_owner(plan, SAVE_DIALOG_OWNER.get())
}

#[cfg(target_os = "windows")]
fn run_save_dialog_for_owner(
    plan: &crate::policy::DownloadPlan,
    owner: Option<::windows::Win32::Foundation::HWND>,
) -> Option<PathBuf> {
    use ::windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use ::windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use ::windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOREADONLYRETURN, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
        FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
        SIGDN_FILESYSPATH,
    };
    use ::windows_core::{PCWSTR, w};
    use webview2_com::take_pwstr;

    crate::guards::guard_real_web_view("save dialog");
    let dialog: IFileSaveDialog = {
        // SAFETY: Runs on GPUI's STA UI thread after `OleInitialize`; creates an in-process
        // `FileSaveDialog` COM object with no outer unknown.
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }
    }
    .ok()?;

    // SAFETY: `dialog` is a live `IFileSaveDialog` COM pointer on the owning STA thread.
    unsafe {
        if let Ok(opts) = dialog.GetOptions() {
            let flags = opts
                | FOS_OVERWRITEPROMPT
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOREADONLYRETURN;
            let _ = dialog.SetOptions(flags);
        }
        let image_filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("Images"),
                pszSpec: w!("*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.svg"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("All Files"),
                pszSpec: w!("*.*"),
            },
        ];
        let all_filters = [COMDLG_FILTERSPEC {
            pszName: w!("All Files"),
            pszSpec: w!("*.*"),
        }];
        let specs: &[COMDLG_FILTERSPEC] = if plan.image_filters {
            &image_filters
        } else {
            &all_filters
        };
        let _ = dialog.SetFileTypes(specs);
        let _ = dialog.SetFileTypeIndex(1);

        if let Some(dir) = plan.default_path.parent()
            && !dir.as_os_str().is_empty()
            && let Ok(wide_dir) = encode_wide(&dir.to_string_lossy())
            && let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide_dir.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&folder);
        }
        if let Some(name) = plan.default_path.file_name()
            && let Ok(wide_name) = encode_wide(&name.to_string_lossy())
        {
            let _ = dialog.SetFileName(PCWSTR(wide_name.as_ptr()));
        }
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let selected = take_pwstr(raw);
        (!selected.is_empty()).then(|| PathBuf::from(selected))
    }
}

/// Deferred `DownloadStarting` payload awaiting its save dialog outside the COM callback.
/// Always cancels uncommitted downloads and completes the deferral on drop.
#[cfg(target_os = "windows")]
pub(super) struct DeferredDownload {
    args: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DownloadStartingEventArgs,
    op: Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DownloadOperation>,
    deferral: Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral>,
    plan: crate::policy::DownloadPlan,
    suggested: String,
    committed: bool,
}

#[cfg(target_os = "windows")]
impl DeferredDownload {
    pub(super) fn cancel_and_complete(mut self) {
        self.committed = false;
        self.finish();
    }

    fn commit_and_complete(mut self) {
        self.committed = true;
        self.finish();
    }

    fn finish(&mut self) {
        if let Some(deferral) = self.deferral.take() {
            if !self.committed {
                // SAFETY: `args` remains valid until `deferral.Complete()` returns.
                let _ = unsafe { self.args.SetCancel(true) };
            }
            // SAFETY: `deferral` is completed once on the STA UI thread.
            let _ = unsafe { deferral.Complete() };
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for DeferredDownload {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Handles `ICoreWebView2_4::DownloadStarting` by taking a deferral and posting the save dialog
/// to `child_hwnd` so no modal message loop runs synchronously inside the COM callback.
#[cfg(target_os = "windows")]
pub(super) fn on_download_starting(
    shared: &std::rc::Rc<super::Shared>,
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DownloadStartingEventArgs,
) {
    use ::windows::Win32::Foundation::{LPARAM, WPARAM};
    use ::windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    use ::windows_core::PWSTR;
    use webview2_com::take_pwstr;

    let hwnd = shared.child_hwnd.get();
    if shared.closed.get() || hwnd.is_invalid() {
        // SAFETY: `args` is live during `DownloadStarting`.
        let _ = unsafe { args.SetCancel(true) };
        return;
    }
    // SAFETY: `args` is live during `DownloadStarting`; `SetHandled(true)` hides default UI.
    let (op, raw_path, mime, deferral) = unsafe {
        let _ = args.SetHandled(true);
        let Ok(deferral) = args.GetDeferral() else {
            let _ = args.SetCancel(true);
            return;
        };
        let op = args.DownloadOperation().ok();
        let mut rp = PWSTR::null();
        let raw_path = args
            .ResultFilePath(&mut rp)
            .ok()
            .map(|()| take_pwstr(rp))
            .unwrap_or_default();
        let mime = op
            .as_ref()
            .and_then(|o| {
                let mut m = PWSTR::null();
                o.MimeType(&mut m).ok().map(|()| take_pwstr(m))
            })
            .unwrap_or_default();
        (op, raw_path, mime, deferral)
    };
    let suggested = download_suggested_leaf(&raw_path);
    let plan = crate::policy::download_plan(&suggested, &mime, &shared.host.downloads_dir);
    let item = DeferredDownload {
        args: args.clone(),
        op,
        deferral: Some(deferral),
        plan,
        suggested,
        committed: false,
    };
    shared.pending_downloads.borrow_mut().push_back(item);
    // SAFETY: `hwnd` was verified live above; `WM_DEFERRED_DOWNLOAD` runs outside the callback.
    let posted = unsafe {
        PostMessageW(
            Some(hwnd),
            super::env::WM_DEFERRED_DOWNLOAD,
            WPARAM(0),
            LPARAM(0),
        )
    };
    if posted.is_err()
        && let Some(failed) = shared.pending_downloads.borrow_mut().pop_back()
    {
        failed.cancel_and_complete();
    }
}

/// Drains queued deferred downloads sequentially, preventing nested modal save dialogs.
#[cfg(target_os = "windows")]
pub(super) fn run_deferred_downloads(shared: &std::rc::Rc<super::Shared>) {
    if shared.download_dialog_open.replace(true) {
        return;
    }
    struct OpenGuard<'a>(&'a std::cell::Cell<bool>);
    impl Drop for OpenGuard<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let _guard = OpenGuard(&shared.download_dialog_open);
    loop {
        let next = shared.pending_downloads.borrow_mut().pop_front();
        let Some(item) = next else {
            break;
        };
        run_one_deferred_download(shared, item);
    }
}

#[cfg(target_os = "windows")]
fn run_one_deferred_download(shared: &std::rc::Rc<super::Shared>, item: DeferredDownload) {
    use ::windows_core::PCWSTR;

    use crate::events::BrowserEvent;

    let is_gone = || shared.closed.get() || shared.child_hwnd.get().is_invalid();
    if is_gone() {
        item.cancel_and_complete();
        return;
    }
    shared.emit(BrowserEvent::DownloadStarted {
        suggested: item.suggested.clone(),
    });
    if is_gone() {
        item.cancel_and_complete();
        return;
    }
    let owner = owner_hwnd_for_dialog(shared.parent_hwnd);
    let chosen = with_dialog_owner(owner, || {
        let choose = &shared.host.choose_download_path;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| choose(&item.plan)))
            .ok()
            .flatten()
    });
    // Re-check after the modal message loop returns before touching disk, `args`, or events.
    if is_gone() {
        item.cancel_and_complete();
        return;
    }
    let Some(path) = chosen else {
        item.cancel_and_complete();
        shared.emit(BrowserEvent::DownloadFailed {
            reason: "cancelled".into(),
        });
        return;
    };
    let Ok(wide) = encode_wide(&path.to_string_lossy()) else {
        item.cancel_and_complete();
        shared.emit(BrowserEvent::DownloadFailed {
            reason: "invalid download path".into(),
        });
        return;
    };
    let _ = std::fs::remove_file(&path);
    // SAFETY: `item.args` stays live until `item` completes its deferral; `wide` is NUL-terminated.
    if unsafe { item.args.SetResultFilePath(PCWSTR(wide.as_ptr())) }.is_err() {
        item.cancel_and_complete();
        shared.emit(BrowserEvent::DownloadFailed {
            reason: "failed to assign download path".into(),
        });
        return;
    }
    if let Some(op) = item.op.as_ref() {
        attach_download_state_handler(shared, op, path);
    }
    item.commit_and_complete();
}

#[cfg(target_os = "windows")]
fn attach_download_state_handler(
    shared: &std::rc::Rc<super::Shared>,
    op: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DownloadOperation,
    done_path: PathBuf,
) {
    use std::cell::Cell;
    use std::rc::Rc;

    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED, COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED,
    };
    use webview2_com::StateChangedEventHandler;

    use crate::events::BrowserEvent;

    let weak = Rc::downgrade(shared);
    let token_cell = Rc::new(Cell::new(None::<i64>));
    let token_in_cb = Rc::clone(&token_cell);
    let state_h = StateChangedEventHandler::create(Box::new(move |op_opt, _| {
        if let Some(o) = op_opt {
            super::guarded(|| {
                let revoke = || {
                    if let Some(tok) = token_in_cb.take() {
                        // SAFETY: `o` is live during `StateChanged`; `tok` was registered on `o`.
                        let _ = unsafe { o.remove_StateChanged(tok) };
                    }
                };
                let Some(s) = weak.upgrade().filter(|s| !s.closed.get()) else {
                    revoke();
                    return;
                };
                // SAFETY: `o` is a live `ICoreWebView2DownloadOperation` during `StateChanged`.
                let state = unsafe {
                    let mut st = Default::default();
                    o.State(&mut st).ok().map(|()| st)
                };
                match state {
                    Some(st) if st == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED => {
                        revoke();
                        s.emit(BrowserEvent::DownloadFinished {
                            path: done_path.clone(),
                        });
                    }
                    Some(st) if st == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED => {
                        // SAFETY: `o` is live; query interrupt reason for diagnostics.
                        let code = unsafe {
                            let mut r = Default::default();
                            o.InterruptReason(&mut r).map(|()| r.0).unwrap_or(0)
                        };
                        revoke();
                        s.emit(BrowserEvent::DownloadFailed {
                            reason: format!("download interrupted ({code})"),
                        });
                    }
                    _ => {}
                }
            });
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: `op` and `state_h` are valid COM pointers on the STA UI thread.
    if unsafe { op.add_StateChanged(&state_h, &mut token) }.is_ok() {
        token_cell.set(Some(token));
    }
}

#[cfg(test)]
mod tests {
    use super::download_suggested_leaf;
    use crate::bridge::PORTAL_BRIDGE_HANDLER;
    use crate::embed::PORTAL_EMBED_BRIDGE_HANDLER;
    use crate::policy;
    use crate::windows::handlers::{
        MAX_BRIDGE_PAYLOAD_BYTES, NewWindowAction, WebMessageRoute, canonical_portal_origin,
        decide_new_window, decode_script_result, is_allowed_portal_origin, is_http_or_https,
        is_renderer_crash, nav_key, permission_name, route_web_message, should_forward_accelerator,
    };

    #[test]
    fn suggested_leaf_strips_windows_and_posix_directories() {
        assert_eq!(
            download_suggested_leaf(r"C:\Users\alice\Downloads\report.pdf"),
            "report.pdf"
        );
        assert_eq!(download_suggested_leaf("/tmp/sub/img.png"), "img.png");
        assert_eq!(download_suggested_leaf("plain.txt"), "plain.txt");
        assert_eq!(download_suggested_leaf(""), "");
    }

    #[test]
    fn portal_origin_validation_matches_strict_loopback_contract() {
        let pinned = "http://127.0.0.1:41937";
        assert_eq!(canonical_portal_origin(pinned).as_deref(), Some(pinned));
        assert!(is_allowed_portal_origin(
            pinned,
            "http://127.0.0.1:41937/index.html#/settings"
        ));
        assert!(is_allowed_portal_origin(
            "http://localhost:41937",
            "HTTP://LOCALHOST:41937/x"
        ));
        for bad in [
            "",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:41938",
            "https://127.0.0.1:41937",
            "http://localhost:41937",
            "http://user@127.0.0.1:41937",
            "https://example.com",
            "http://127.0.0.1:41937\n",
            "about:blank",
        ] {
            assert!(!is_allowed_portal_origin(pinned, bad), "{bad:?}");
        }
        assert!(is_http_or_https("HTTPS://example.com") && !is_http_or_https("file:///tmp/a"));
    }

    #[test]
    fn plugin_host_receives_its_own_unnamed_webview2_messages() {
        use crate::embed::{PLUGIN_HOST_HANDLER, PLUGIN_HOST_PATH, plugin_host_options};
        let options = plugin_host_options(String::new());
        let pinned = "http://127.0.0.1:41234";
        let url = format!("{pinned}{PLUGIN_HOST_PATH}");
        for raw in [
            r#"{"type":"guest.pluginHost","payload":{"method":"desktopPluginsRoot","id":"ph-1","op":"bridge","args":[]}}"#,
            r#"{"type":"guest.pluginHost","payload":{"op":"ready"}}"#,
        ] {
            let route = |source, origin| {
                route_web_message(raw, source, false, origin, &options.bridge_handlers)
            };
            assert_eq!(
                route(&url, Some(pinned)),
                WebMessageRoute::Bridge {
                    handler: PLUGIN_HOST_HANDLER.into(),
                    payload: raw.into(),
                }
            );
            assert_eq!(route(&url, None), WebMessageRoute::Ignore);
            assert_eq!(
                route(&url, Some("http://127.0.0.1:41235")),
                WebMessageRoute::Ignore
            );
            assert_eq!(route("about:blank", Some(pinned)), WebMessageRoute::Ignore);
            assert_eq!(
                route_web_message(raw, &url, false, Some(pinned), &[]),
                WebMessageRoute::Ignore
            );
        }
    }

    #[test]
    fn route_web_message_rejects_external_and_handles_portal_bridge_objects() {
        let handlers = vec![
            PORTAL_BRIDGE_HANDLER.to_owned(),
            PORTAL_EMBED_BRIDGE_HANDLER.to_owned(),
            "hermesExternal".to_owned(),
        ];
        let origin = "http://127.0.0.1:5000";
        for ext in [
            r#"{"handler":"hermesExternal","href":"https://example.com/a","trusted":true,"button":0}"#,
            r#"{"handler":"hermesExternal","href":"https://example.com/a","trusted":false,"button":0}"#,
            r#"{"handler":"hermesExternal","href":"javascript:alert(1)","trusted":true,"button":0}"#,
        ] {
            assert_eq!(
                route_web_message(ext, "https://any.example/", false, None, &handlers),
                WebMessageRoute::Ignore
            );
            assert_eq!(
                route_web_message(
                    ext,
                    "http://127.0.0.1:5000/index.html",
                    true,
                    Some(origin),
                    &handlers
                ),
                WebMessageRoute::Ignore
            );
        }
        let env = r#"{"v":1,"kind":"evt","type":"guest.ready","payload":{"route":"/settings"}}"#;
        assert_eq!(
            route_web_message(
                env,
                "http://127.0.0.1:5000/index.html",
                true,
                Some(origin),
                &handlers
            ),
            WebMessageRoute::Bridge {
                handler: PORTAL_BRIDGE_HANDLER.into(),
                payload: env.into(),
            }
        );
        assert_eq!(
            route_web_message(env, "https://evil.example/", true, Some(origin), &handlers),
            WebMessageRoute::Ignore
        );
        assert_eq!(
            route_web_message(env, "http://127.0.0.1:5000/", true, None, &handlers),
            WebMessageRoute::Ignore
        );
        let huge = "a".repeat(MAX_BRIDGE_PAYLOAD_BYTES + 1);
        assert_eq!(
            route_web_message(
                &huge,
                "http://127.0.0.1:5000/",
                true,
                Some(origin),
                &handlers
            ),
            WebMessageRoute::Ignore
        );
    }

    #[test]
    fn decide_new_window_requires_user_initiation_and_admitted_url() {
        assert_eq!(
            decide_new_window("https://example.com/a", true),
            NewWindowAction::OpenExternal("https://example.com/a".into())
        );
        assert_eq!(
            decide_new_window("  http://example.com/b  ", true),
            NewWindowAction::OpenExternal("http://example.com/b".into())
        );
        for (uri, is_user, origin) in [
            ("https://example.com/a", false, "https://example.com"),
            (
                "https://secret.example/x?token=abc",
                false,
                "https://secret.example",
            ),
            ("javascript:alert(1)", true, "javascript:"),
            ("file:///C:/Windows/win.ini", true, "file:"),
            ("data:text/html,hi", true, "data:"),
            ("mailto:a@example.com", true, "mailto:"),
            ("https://example.com/\n", true, "https://example.com"),
            ("not a url", true, "<unparseable>"),
            ("", true, "<unparseable>"),
        ] {
            assert_eq!(
                decide_new_window(uri, is_user),
                NewWindowAction::DenyPopup {
                    origin: origin.into()
                },
                "uri={uri:?} is_user={is_user}"
            );
        }
    }

    #[test]
    fn accelerators_permissions_and_helpers_match_policy() {
        for vk in *b"KPNTWQB19" {
            assert!(should_forward_accelerator(
                u32::from(vk),
                true,
                false,
                false
            ));
            assert!(!should_forward_accelerator(
                u32::from(vk),
                false,
                false,
                false
            ));
            assert!(!should_forward_accelerator(
                u32::from(vk),
                true,
                true,
                false
            ));
        }
        assert!(should_forward_accelerator(0xBC, true, false, false));
        for kept in *b"CVXAZYF" {
            assert!(!should_forward_accelerator(
                u32::from(kept),
                true,
                false,
                false
            ));
        }
        assert!(!should_forward_accelerator(0x1B, false, false, false));
        for kind in 0..=15 {
            assert!(!policy::is_permission_allowed(permission_name(kind)));
        }
        assert!(is_renderer_crash(0) && is_renderer_crash(1) && !is_renderer_crash(6));
        assert_eq!((nav_key(0), nav_key(42)), (1, 42));
        assert_eq!(decode_script_result("null".into()), "");
        assert_eq!(decode_script_result("\"ok\"".into()), "ok");
        assert_eq!(decode_script_result("123".into()), "123");
    }
}
