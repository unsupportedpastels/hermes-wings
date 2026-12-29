//! Test-isolation guards preventing unit tests from spawning a real webview.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static REAL_WEB_VIEW_DENIED: AtomicBool = AtomicBool::new(false);

/// Forbids creating a real platform webview for the rest of this process.
/// Downstream binary and integration tests call this up front because this
/// library's `cfg(test)` flag is inactive when compiled as a dependency.
pub fn deny_real_web_view() {
    REAL_WEB_VIEW_DENIED.store(true, Ordering::SeqCst);
}

/// Returns `true` when real platform webviews are forbidden in this process
/// (under `cfg(test)`, after [`deny_real_web_view`], or when the shared
/// [`wings_protocol::credentials::os_keychain_denied`] isolation guard is set).
pub fn real_web_view_denied() -> bool {
    real_web_view_denied_with(cfg!(test), &REAL_WEB_VIEW_DENIED)
}

fn real_web_view_denied_with(in_test: bool, flag: &AtomicBool) -> bool {
    in_test || flag.load(Ordering::SeqCst) || wings_protocol::credentials::os_keychain_denied()
}

/// Panics if a real platform webview operation is reached while denied.
pub(crate) fn guard_real_web_view(op: &str) {
    assert!(
        !real_web_view_denied(),
        "real web view {op} reached under test; tests must use RecordingWebView"
    );
}

thread_local! {
    static RECORDING_BACKEND_OPT_IN: Cell<bool> = const { Cell::new(false) };
}

/// Makes [`backend_available`] return `true` on the current thread while the
/// real backend is denied (tests and harnesses), so a test driving a pane with
/// [`crate::RecordingWebView`] sees browser controls. Opt-in per test thread.
pub fn opt_in_recording_backend() {
    RECORDING_BACKEND_OPT_IN.with(|c| c.set(true));
}

/// Whether a webview backend is available: `true` only where the real backend
/// exists (`WKWebView`, `WebView2`, or `WebKitGTK` on X11/XWayland). Under
/// `cfg(test)` (or after [`deny_real_web_view`]), returns `false` unless the
/// current thread called [`opt_in_recording_backend`].
pub fn backend_available() -> bool {
    if real_web_view_denied() {
        return RECORDING_BACKEND_OPT_IN.with(Cell::get);
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos::webkit_present()
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::backend_available()
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::backend_available()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

pub(crate) fn unsupported_message() -> &'static str {
    #[cfg(target_os = "linux")]
    if !real_web_view_denied() {
        return crate::linux::unavailable_message();
    }
    "this platform has no in-app webview yet"
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        RECORDING_BACKEND_OPT_IN, backend_available, guard_real_web_view, opt_in_recording_backend,
        real_web_view_denied, real_web_view_denied_with,
    };
    use crate::{BrowserEvent, BrowserHost, WebViewConfig, new_web_view};

    struct ResetOptIn;

    impl Drop for ResetOptIn {
        fn drop(&mut self) {
            RECORDING_BACKEND_OPT_IN.with(|c| c.set(false));
        }
    }

    #[test]
    fn real_web_view_is_denied_under_test_and_the_mock_is_what_tests_get() {
        assert!(real_web_view_denied());
        assert!(
            !backend_available(),
            "no backend under test unless a test opts in"
        );
        assert!(std::panic::catch_unwind(|| guard_real_web_view("new")).is_err());
        let log: Rc<dyn Fn(&BrowserEvent)> = Rc::new(|_| {});
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                BrowserHost::system(log.clone())
            }))
            .is_err(),
            "the system host (OS browser, save dialog) is unreachable under test"
        );
    }

    #[gpui::test]
    fn new_web_view_returns_the_recording_mock_under_test(cx: &mut gpui::TestAppContext) {
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let log = Rc::new(RefCell::new(Vec::new()));
            let host = BrowserHost::recording(log, Rc::new(RefCell::new(Vec::new())), None);
            let config = WebViewConfig {
                profile: Some("work".into()),
            };
            let (mut view, native) = new_web_view(&config, host, window, cx).expect("mock backend");
            assert!(native.is_none(), "no platform view under test");
            assert_eq!(view.partition(), "persist:hermes-preview-work");
            view.load_url("https://example.com/").unwrap();
            assert_eq!(view.nav_state().url, "https://example.com/");
        });
    }

    #[test]
    fn backend_presence_is_opt_in_per_test_thread() {
        let other = std::thread::spawn(|| {
            opt_in_recording_backend();
            backend_available()
        });
        assert!(other.join().unwrap(), "the opted-in thread sees a backend");
        assert!(
            !backend_available(),
            "opting in elsewhere does not leak into this test"
        );
        {
            let _reset = ResetOptIn;
            opt_in_recording_backend();
            assert!(backend_available());
        }
        assert!(
            !backend_available(),
            "opt-in resets before exit so single-threaded runners stay clean"
        );
    }

    #[test]
    fn real_web_view_denied_honors_flag_and_shared_os_keychain_guard() {
        let local_flag = AtomicBool::new(false);
        assert!(real_web_view_denied_with(true, &local_flag));
        assert_eq!(
            real_web_view_denied_with(false, &local_flag),
            wings_protocol::credentials::os_keychain_denied()
        );
        local_flag.store(true, Ordering::SeqCst);
        assert!(real_web_view_denied_with(false, &local_flag));
        local_flag.store(false, Ordering::SeqCst);
        wings_protocol::credentials::deny_os_keychain();
        assert!(
            real_web_view_denied_with(false, &local_flag),
            "shared os_keychain_denied guard must deny real webviews even when cfg!(test) is false"
        );
    }
}
