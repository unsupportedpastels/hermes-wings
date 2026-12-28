//! Platform-neutral webview backend trait, host callbacks, and constructor.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::{Component, PathBuf};
use std::rc::Rc;

use crate::events::{BrowserEvent, LoadRefused, NavState, WebViewConfig, WebViewInitOptions};
use crate::guards::{guard_real_web_view, real_web_view_denied};
use crate::policy::{self, DownloadPlan, FilePin, FileScopeContext};
use crate::recording::RecordingWebView;

/// Error message returned by [`new_web_view`] on platforms without a native backend.
pub(crate) const UNSUPPORTED_PLATFORM_MSG: &str = "This platform has no in-app browser yet.";

/// Callback choosing a destination path for a download; `None` cancels it.
pub type DownloadPathChooser = Rc<dyn Fn(&DownloadPlan) -> Option<PathBuf>>;

/// Optional predicate returning `true` when a navigation URL must be blocked
/// (for example the embedded loopback origin in [`crate::PreviewWebViewHost`]).
pub type NavigationBlockPredicate = Rc<dyn Fn(&str) -> bool>;

/// Host callbacks invoked when the webview delegates external actions.
/// Injected so tests and harnesses record instead of launching a browser or
/// opening a save dialog.
#[derive(Clone)]
pub struct BrowserHost {
    /// Opens an admitted URL in the OS browser.
    pub open_external: Rc<dyn Fn(&str)>,
    /// Asks where a download goes; `None` cancels it.
    ///
    /// Contract: a returned path is **replaced**. The backend deletes any file
    /// already there before writing the download, so return a path only after
    /// the user confirmed it in a save dialog (as [`BrowserHost::system`] does).
    /// A chooser without a dialog must return a path that does not exist yet.
    pub choose_download_path: DownloadPathChooser,
    /// Receives every [`BrowserEvent`].
    pub on_event: Rc<dyn Fn(&BrowserEvent)>,
    /// Optional predicate blocking in-page navigations and redirects before load.
    pub block_navigation: Option<NavigationBlockPredicate>,
    pub file_scope: Rc<FileScopeContext>,
    pub downloads_dir: PathBuf,
}

impl BrowserHost {
    /// The production host: the OS browser, the platform save dialog, the
    /// user's Downloads folder, and this machine's file-scope folders.
    pub fn system(on_event: Rc<dyn Fn(&BrowserEvent)>) -> Self {
        guard_real_web_view("BrowserHost::system");
        Self {
            open_external: Rc::new(|url| {
                let _ = open_external_url_safely(url);
            }),
            choose_download_path: Rc::new(system_choose_download_path),
            on_event,
            block_navigation: None,
            file_scope: Rc::new(FileScopeContext::from_env()),
            downloads_dir: default_downloads_dir(),
        }
    }

    /// A host that records instead of acting; for tests and native harnesses.
    pub fn recording(
        log: Rc<RefCell<Vec<BrowserEvent>>>,
        opened: Rc<RefCell<Vec<String>>>,
        download_to: Option<PathBuf>,
    ) -> Self {
        let downloads_dir = std::env::temp_dir();
        Self {
            open_external: Rc::new(move |url| {
                push_bounded(
                    &mut opened.borrow_mut(),
                    url.to_string(),
                    MAX_RECORDED_EVENTS,
                );
            }),
            choose_download_path: Rc::new(move |_| download_to.clone()),
            on_event: Rc::new(move |e| {
                push_bounded(&mut log.borrow_mut(), e.clone(), MAX_RECORDED_EVENTS);
            }),
            block_navigation: None,
            file_scope: Rc::new(FileScopeContext::from_env()),
            downloads_dir,
        }
    }

    /// Returns `true` when [`Self::block_navigation`] refuses `url`.
    pub(crate) fn blocks_navigation(&self, url: &str) -> bool {
        self.block_navigation.as_ref().is_some_and(|pred| pred(url))
    }
}

/// Maximum events or opened URLs retained by [`BrowserHost::recording`].
const MAX_RECORDED_EVENTS: usize = 4_096;

fn validate_env_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw.filter(|v| !v.is_empty())?;
    let path = PathBuf::from(raw);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    Some(path)
}

#[cfg(unix)]
fn unix_downloads_dir_with(
    macos: bool,
    get_var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if !macos && let Some(xdg) = validate_env_dir(get_var("XDG_DOWNLOAD_DIR").as_deref()) {
        return Some(xdg);
    }
    validate_env_dir(get_var("HOME").as_deref()).map(|h| h.join("Downloads"))
}

fn default_downloads_dir() -> PathBuf {
    #[cfg(unix)]
    let dir = unix_downloads_dir_with(cfg!(target_os = "macos"), |name| std::env::var_os(name));
    #[cfg(not(unix))]
    let dir = validate_env_dir(
        dirs::download_dir()
            .as_deref()
            .map(std::path::Path::as_os_str),
    )
    .or_else(|| {
        validate_env_dir(dirs::home_dir().as_deref().map(std::path::Path::as_os_str))
            .map(|h| h.join("Downloads"))
    });
    dir.unwrap_or_else(std::env::temp_dir)
}

fn push_bounded<T>(buf: &mut Vec<T>, item: T, cap: usize) {
    if buf.len() >= cap {
        let drop_count = buf.len() + 1 - cap;
        buf.drain(..drop_count);
    }
    buf.push(item);
}

#[cfg(target_os = "macos")]
fn system_choose_download_path(plan: &DownloadPlan) -> Option<PathBuf> {
    crate::macos::run_save_panel(plan)
}

#[cfg(target_os = "windows")]
fn system_choose_download_path(plan: &DownloadPlan) -> Option<PathBuf> {
    crate::windows::run_save_dialog(plan)
}

#[cfg(target_os = "linux")]
fn system_choose_download_path(plan: &DownloadPlan) -> Option<PathBuf> {
    crate::linux::run_save_panel(plan)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn system_choose_download_path(_plan: &DownloadPlan) -> Option<PathBuf> {
    None
}

/// Validates and canonicalizes an external URL, permitting only `http://` and `https://`
/// with a host while rejecting NUL bytes, control characters, empty input, and leading `-`.
/// Returns `url::Url::as_str()` so callers never forward raw unnormalized input.
/// Kept self-contained because `wings-webview` does not depend on `wings-platform`.
fn validate_external_url(url: &str) -> Result<String, String> {
    if url.chars().any(|c| c == '\0' || c.is_control()) {
        return Err("external URL contains disallowed control characters".into());
    }
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("external URL is empty".into());
    }
    if trimmed.starts_with('-') {
        return Err("external URL must not start with '-'".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("external URL scheme must be http or https".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "external URL is malformed".to_owned())?;
    match parsed.scheme() {
        "http" | "https" if parsed.has_host() => Ok(parsed.into()),
        _ => Err("external URL is missing a valid target".into()),
    }
}

/// Encodes `value` as NUL-terminated UTF-16 for Win32 wide-string APIs,
/// rejecting any embedded NUL so callers cannot truncate the string at FFI.
#[cfg(any(windows, test))]
pub(crate) fn encode_wide_nul(value: &str) -> Result<Vec<u16>, String> {
    if value.contains('\0') {
        return Err("external URL contains embedded NUL".into());
    }
    Ok(value.encode_utf16().chain(std::iter::once(0)).collect())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_xdg_open_in(path: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("xdg-open"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_external_command_for(bin: &std::path::Path, url: &str) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(bin);
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(target_os = "macos")]
fn open_external_command(url: &str) -> std::process::Command {
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("/usr/bin/open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(windows)]
fn shell_execute_open(wide_url: &[u16]) -> Result<(), String> {
    const SW_SHOWNORMAL: i32 = 1;
    const OPEN_VERB: [u16; 5] = [b'o' as u16, b'p' as u16, b'e' as u16, b'n' as u16, 0];
    #[link(name = "shell32")]
    // SAFETY: Declaration matches the Win32 `ShellExecuteW` signature in `shellapi.h` (`HINSTANCE` is pointer-sized).
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    // SAFETY: `OPEN_VERB` and `wide_url` are valid NUL-terminated UTF-16 slices live for the
    // duration of the synchronous `ShellExecuteW` call; unused pointer arguments are null.
    let rc = unsafe {
        ShellExecuteW(
            core::ptr::null_mut(),
            OPEN_VERB.as_ptr(),
            wide_url.as_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {rc}"))
    }
}

/// Validates and launches `url` via the OS URL handler on a detached helper thread
/// without blocking the UI thread (and reaping the child via `.status()` on Unix).
fn open_external_url_safely(url: &str) -> Result<(), String> {
    let normalized = validate_external_url(url)?;
    #[cfg(windows)]
    let wide_url = encode_wide_nul(&normalized)?;
    if real_web_view_denied() {
        return Err("external open disabled in test".into());
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "macos")]
        let mut cmd = open_external_command(&normalized);
        #[cfg(not(target_os = "macos"))]
        let mut cmd = {
            let path = std::env::var_os("PATH")
                .ok_or_else(|| "external URL opener (xdg-open) was not found".to_owned())?;
            let bin = find_xdg_open_in(&path)
                .ok_or_else(|| "external URL opener (xdg-open) was not found".to_owned())?;
            open_external_command_for(&bin, &normalized)
        };
        std::thread::Builder::new()
            .name("wings-open-url".into())
            .spawn(move || {
                let _ = cmd.status();
            })
            .map(|_| ())
            .map_err(|err| format!("failed to spawn external opener thread: {err}"))
    }
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("wings-open-url".into())
            .spawn(move || {
                let _ = shell_execute_open(&wide_url);
            })
            .map(|_| ())
            .map_err(|err| format!("failed to spawn external opener thread: {err}"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = normalized;
        Err("external open unsupported on this platform".into())
    }
}

/// Low-level platform webview backend interface.
pub trait WebViewBackend {
    /// Loads an http(s) URL normalized by [`policy::preview_http_url_target`]
    /// (`0.0.0.0` becomes `127.0.0.1`), or `about:blank`.
    fn load_url(&mut self, url: &str) -> Result<(), LoadRefused>;
    /// Loads a local file (path or `file:` URL), pinned per
    /// [`policy::file_pin_for`]: the page may read its own folder, or only itself in a shared
    /// folder. It is served through the private `hermes-preview:` scheme ([`policy::PREVIEW_SCHEME`]), one opaque origin
    /// per pin, and every request is judged by [`policy::open_preview_response`];
    /// [`NavState::url`] still shows the `file:///` URL.
    fn load_file(&mut self, path_or_url: &str) -> Result<(), LoadRefused>;
    /// Renders remote HTML with no file access and no site origin (no base URL,
    /// so untrusted HTML cannot act as another origin for cookies or storage).
    fn load_html(&mut self, html: &str);
    /// Turns the platform web inspector on or off (off by default).
    fn set_inspectable(&mut self, on: bool);
    fn go_back(&mut self);
    fn go_forward(&mut self);
    fn reload(&mut self);
    fn stop(&mut self);
    fn nav_state(&self) -> NavState;
    /// The committed local document's pin, if any.
    fn file_pin(&self) -> Option<FilePin>;
    /// The website data partition this view uses.
    fn partition(&self) -> String;
    /// Runs page JavaScript and invokes `done` with the string result (or error).
    fn evaluate_script(&mut self, script: &str, done: Box<dyn FnOnce(Result<String, String>)>);
    /// Runs an editing verb on the focused field through the platform engine.
    fn edit_command(&mut self, _command: crate::EditCommand) -> Result<(), String> {
        Err(UNSUPPORTED_PLATFORM_MSG.into())
    }
    /// Positions a child-window webview to logical `bounds` scaled by `scale`.
    fn sync_bounds(&mut self, _bounds: Option<gpui::Bounds<gpui::Pixels>>, _scale: f32) {}
    /// Shows or hides a child-window webview when active state or overlays change.
    fn set_visible(&mut self, _visible: bool) {}
    /// Takes a closed page out of the window, so the system frees its drawing surfaces.
    fn set_parked(&mut self, _parked: bool) {}
    /// Sets the backend's default backing color behind page content.
    fn set_background_rgba(&mut self, _r: u8, _g: u8, _b: u8, _a: u8) {}
    /// Clips the native layer to `radius_pt` (logical points) on the selected corners.
    fn set_corner_clip(&mut self, _radius_pt: f32, _mask: crate::events::CornerMask) {}
    /// Watches the platform's view object without keeping it alive; `None` when there is none.
    fn release_witness(&self) -> Option<crate::host::ReleaseWitness> {
        None
    }
    /// Pumps backend-owned platform events when the host loop does not drive them.
    fn pump_events(&mut self) {}
}

/// The URL a host load goes to: `about:blank`, or a normalized http(s) target.
pub(crate) fn host_load_url(url: &str) -> Result<String, LoadRefused> {
    if url.trim() == "about:blank" {
        return Ok("about:blank".into());
    }
    policy::preview_http_url_target(url)
        .map(|t| t.url)
        .ok_or(LoadRefused::UnsupportedScheme)
}

/// Creates a webview for `config`, returning its `NativeView` element when real.
/// Under test (or after [`crate::deny_real_web_view`]), returns a
/// [`RecordingWebView`] and `None`. Fails on platforms without a backend.
pub fn new_web_view(
    config: &WebViewConfig,
    host: BrowserHost,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Result<(Box<dyn WebViewBackend>, Option<gpui::NativeView>), String> {
    new_web_view_with_options(config, &WebViewInitOptions::default(), host, window, cx)
}

/// Creates a webview for `config` with explicit [`WebViewInitOptions`]
/// (partition override, document-start user scripts, and bridge handlers).
pub fn new_web_view_with_options(
    config: &WebViewConfig,
    options: &WebViewInitOptions,
    host: BrowserHost,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Result<(Box<dyn WebViewBackend>, Option<gpui::NativeView>), String> {
    if real_web_view_denied() {
        return Ok((
            Box::new(RecordingWebView::with_options(config, options, host)),
            None,
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let view = crate::macos::WkWebView::with_options(config, options, host);
        let native = view.attach(window, cx)?;
        Ok((Box::new(view), Some(native)))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = cx;
        let view = crate::windows::WebView2::with_options(config, options, host, window)?;
        Ok((Box::new(view), None))
    }
    #[cfg(target_os = "linux")]
    {
        let _ = cx;
        let view = crate::linux::LinuxWebView::with_options(config, options, host, window)
            .map_err(|err| err.to_string())?;
        Ok((Box::new(view), None))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (config, options, host, window, cx);
        Err(UNSUPPORTED_PLATFORM_MSG.into())
    }
}

#[cfg(test)]
mod tests {
    use super::{encode_wide_nul, open_external_url_safely, validate_external_url};
    use crate::guards::{deny_real_web_view, real_web_view_denied};

    #[test]
    fn open_external_url_safely_validates_and_respects_test_guard() {
        deny_real_web_view();
        assert!(real_web_view_denied());

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://example.com",
            "http:example.com",
            "http://",
            "mailto:",
            "mailto:support@example.com",
            "-a Calculator",
            "https://example.com/\0foo",
            "https://example.com\n",
            "https://example.com\r",
            "https://example.com\t",
            "https://example.com/\x1b",
            "https://example.com/\x7f",
        ] {
            let Err(err) = open_external_url_safely(bad) else {
                panic!("expected rejection for {bad:?}");
            };
            assert_ne!(
                err, "external open disabled in test",
                "invalid URL {bad:?} must fail validation before the test guard"
            );
        }

        for good in [
            "http://example.com",
            "https://example.com/docs?a=1&b=2",
            "  HTTPS://Example.COM/path  ",
            "https://example.com/q?a=%20&b=%TEMP%&c=1",
        ] {
            assert_eq!(
                open_external_url_safely(good),
                Err("external open disabled in test".to_owned()),
                "valid URL {good:?} should pass validation and stop at test guard"
            );
        }

        assert_eq!(
            validate_external_url("  HTTPS://Example.COM/a \"b\"?x=1&y=%20  ").unwrap(),
            "https://example.com/a%20%22b%22?x=1&y=%20"
        );
        assert_eq!(
            validate_external_url("https://example.com/?q=%TEMP%&ok=1").unwrap(),
            "https://example.com/?q=%TEMP%&ok=1"
        );

        #[cfg(target_os = "macos")]
        {
            let normalized = validate_external_url("  HTTPS://Example.COM/a\"b  ").unwrap();
            let cmd = super::open_external_command(&normalized);
            assert_eq!(cmd.get_program(), "/usr/bin/open");
            assert_eq!(
                cmd.get_args().collect::<Vec<_>>(),
                ["https://example.com/a%22b"]
            );
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let normalized = validate_external_url("  HTTPS://Example.COM/a\"b  ").unwrap();
            let bin = std::path::Path::new("/usr/bin/xdg-open");
            let cmd = super::open_external_command_for(bin, &normalized);
            assert_eq!(cmd.get_program(), bin);
            assert_eq!(
                cmd.get_args().collect::<Vec<_>>(),
                ["https://example.com/a%22b"]
            );
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn find_xdg_open_skips_relative_empty_non_executable_and_dirs() {
        use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let root = TempDir(
            std::env::temp_dir().join(format!("wings-wv-url-path-{}", uuid::Uuid::new_v4())),
        );
        let dir_holder = root.0.join("dir_holder");
        let nonexec_dir = root.0.join("nonexec");
        let exec_dir = root.0.join("exec");
        fs::create_dir_all(dir_holder.join("xdg-open")).unwrap();
        fs::create_dir_all(&nonexec_dir).unwrap();
        fs::create_dir_all(&exec_dir).unwrap();

        let nonexec = nonexec_dir.join("xdg-open");
        fs::write(&nonexec, b"nope").unwrap();
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();

        let exec = exec_dir.join("xdg-open");
        fs::write(&exec, b"ok").unwrap();
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).unwrap();

        let joined = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("relative/bin"),
            dir_holder.clone(),
            nonexec_dir.clone(),
            exec_dir,
        ])
        .unwrap();
        assert_eq!(super::find_xdg_open_in(&joined), Some(exec));

        let missing =
            std::env::join_paths([PathBuf::new(), PathBuf::from("."), dir_holder, nonexec_dir])
                .unwrap();
        assert_eq!(super::find_xdg_open_in(&missing), None);
        assert_eq!(super::find_xdg_open_in(std::ffi::OsStr::new("")), None);
    }

    #[test]
    fn encode_wide_nul_encodes_utf16_and_rejects_embedded_nul() {
        assert_eq!(encode_wide_nul("").unwrap(), vec![0]);

        let url = "https://example.com/caf\u{00e9}/\u{1f680}?a=1&b=%20";
        let wide = encode_wide_nul(url).unwrap();
        let expected: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        assert_eq!(wide, expected);
        assert_eq!(wide.last(), Some(&0));
        assert!(!wide[..wide.len() - 1].contains(&0));

        for bad in ["\0", "https://example.com/\0foo", "https://example.com/\0"] {
            assert!(
                encode_wide_nul(bad).is_err(),
                "expected embedded NUL rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn validate_external_url_matches_policy_admit_external_url() {
        for candidate in [
            "",
            "   ",
            "ééé",
            "http:example.com",
            "http:/example.com",
            "http:\\\\example.com",
            "https:/\\example.com",
            "https:example.com",
            "https:/example.com",
            "http://",
            "https://",
            "ht\ttp://example.com",
            "https://example.com/\0foo",
            "https://example.com/\r\nfoo",
            "https://example.com/\tfoo",
            "https://example.com/\x1b",
            "https://example.com/\x7f",
            "https://example.com/\u{0085}",
            "https://example.com/\u{009b}",
            "-a Calculator",
            "mailto:support@example.com",
            "file:///etc/passwd",
            "http://example.com",
            "  HTTPS://Example.COM/path?a=1  ",
            "http://127.0.0.1:8080/ok",
            "https://example.com\\path",
            "https://evil.com\\@good.com",
        ] {
            assert_eq!(
                validate_external_url(candidate).is_ok(),
                crate::policy::admit_external_url(candidate),
                "parity mismatch for {candidate:?}"
            );
        }
        assert_eq!(
            validate_external_url("https://example.com\\path").unwrap(),
            "https://example.com/path"
        );
    }

    #[test]
    fn recording_host_bounds_events_and_opened_urls() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let log = Rc::new(RefCell::new(Vec::new()));
        let opened = Rc::new(RefCell::new(Vec::new()));
        let host = super::BrowserHost::recording(log.clone(), opened.clone(), None);
        let total = super::MAX_RECORDED_EVENTS + 11;
        for i in 0..total {
            (host.open_external)(&format!("https://example.com/{i}"));
            (host.on_event)(&crate::BrowserEvent::OpenedExternally {
                url: format!("https://example.com/{i}"),
            });
        }
        let opened_ref = opened.borrow();
        assert_eq!(opened_ref.len(), super::MAX_RECORDED_EVENTS);
        assert_eq!(
            opened_ref.first().map(String::as_str),
            Some("https://example.com/11")
        );
        assert_eq!(
            opened_ref.last().map(String::as_str),
            Some(format!("https://example.com/{}", total - 1).as_str())
        );
        let log_ref = log.borrow();
        assert_eq!(log_ref.len(), super::MAX_RECORDED_EVENTS);
        assert_eq!(
            log_ref.first(),
            Some(&crate::BrowserEvent::OpenedExternally {
                url: "https://example.com/11".into(),
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_downloads_dir_rejects_bad_env_and_splits_os_paths() {
        use std::ffi::OsString;
        use std::path::PathBuf;

        let dl_of = |macos: bool, h: Option<&str>, xdg: Option<&str>| {
            super::unix_downloads_dir_with(macos, |k| match k {
                "HOME" => h.map(OsString::from),
                "XDG_DOWNLOAD_DIR" => xdg.map(OsString::from),
                _ => None,
            })
        };

        for bad in [None, Some(""), Some("rel/dir"), Some("/tmp/a/../b")] {
            assert_eq!(dl_of(false, bad, None), None, "linux home={bad:?}");
            assert_eq!(dl_of(true, bad, None), None, "macos home={bad:?}");
            assert_eq!(
                dl_of(false, Some("/tmp/h"), bad),
                Some(PathBuf::from("/tmp/h/Downloads")),
                "linux xdg={bad:?}"
            );
        }
        assert_eq!(
            dl_of(false, Some("/tmp/h"), Some("/tmp/dl")),
            Some(PathBuf::from("/tmp/dl"))
        );
        assert_eq!(
            dl_of(false, None, Some("/tmp/dl")),
            Some(PathBuf::from("/tmp/dl"))
        );
        assert_eq!(dl_of(true, None, Some("/tmp/dl")), None);
        assert_eq!(
            dl_of(true, Some("/tmp/h"), Some("/tmp/dl")),
            Some(PathBuf::from("/tmp/h/Downloads"))
        );
    }

    #[test]
    fn host_forwards_lifecycle_hooks_and_recording_defaults_are_noop() {
        use super::{BrowserHost, RecordingWebView, WebViewBackend};
        use crate::{LoadRefused, NavState, SecondarySurface, WebViewConfig, WebViewHost};
        use gpui::{Bounds, Pixels, point, px, size};
        use std::{cell::RefCell, rc::Rc, time::Instant};

        #[derive(Default)]
        struct Log {
            bounds: Vec<(Option<Bounds<Pixels>>, f32)>,
            visible: Vec<bool>,
            bg: Vec<(u8, u8, u8, u8)>,
            pumps: usize,
        }

        struct Spy {
            inner: RecordingWebView,
            log: Rc<RefCell<Log>>,
        }

        impl WebViewBackend for Spy {
            fn load_url(&mut self, u: &str) -> Result<(), LoadRefused> {
                self.inner.load_url(u)
            }
            fn load_file(&mut self, p: &str) -> Result<(), LoadRefused> {
                self.inner.load_file(p)
            }
            fn load_html(&mut self, h: &str) {
                self.inner.load_html(h);
            }
            fn set_inspectable(&mut self, on: bool) {
                self.inner.set_inspectable(on);
            }
            fn go_back(&mut self) {
                self.inner.go_back();
            }
            fn go_forward(&mut self) {
                self.inner.go_forward();
            }
            fn reload(&mut self) {
                self.inner.reload();
            }
            fn stop(&mut self) {
                self.inner.stop();
            }
            fn nav_state(&self) -> NavState {
                self.inner.nav_state()
            }
            fn file_pin(&self) -> Option<crate::policy::FilePin> {
                self.inner.file_pin()
            }
            fn partition(&self) -> String {
                self.inner.partition()
            }
            fn evaluate_script(&mut self, s: &str, d: Box<dyn FnOnce(Result<String, String>)>) {
                self.inner.evaluate_script(s, d);
            }
            fn sync_bounds(&mut self, bounds: Option<Bounds<Pixels>>, scale: f32) {
                self.log.borrow_mut().bounds.push((bounds, scale));
            }
            fn set_visible(&mut self, visible: bool) {
                self.log.borrow_mut().visible.push(visible);
            }
            fn set_background_rgba(&mut self, r: u8, g: u8, b: u8, a: u8) {
                self.log.borrow_mut().bg.push((r, g, b, a));
            }
            fn pump_events(&mut self) {
                self.log.borrow_mut().pumps += 1;
            }
        }

        let bhost = BrowserHost::recording(Default::default(), Default::default(), None);
        let mut rec = RecordingWebView::new(&WebViewConfig::default(), bhost);
        let rect = Bounds::new(point(px(12.0), px(24.0)), size(px(800.0), px(600.0)));
        rec.sync_bounds(Some(rect), 1.5);
        rec.set_visible(true);
        rec.set_background_rgba(1, 2, 3, 255);
        rec.set_corner_clip(14.0, crate::events::CornerMask::ALL);
        rec.pump_events();
        assert!(rec.calls().is_empty());
        let log = Rc::new(RefCell::new(Log::default()));
        let spy = Spy {
            inner: rec,
            log: Rc::clone(&log),
        };
        let mut host = WebViewHost::new();
        host.sync_background(9, 9, 9, 255);
        host.ensure_surface_with(SecondarySurface::Settings, || Ok((Box::new(spy), None)))
            .unwrap();
        let now = Instant::now();
        host.set_active_at(false, now);
        host.set_active_at(false, now);
        host.set_active_at(true, now);
        host.sync_background(16, 32, 48, 255);
        let backend = host.backend_mut().unwrap();
        backend.sync_bounds(Some(rect), 2.0);
        backend.sync_bounds(None, 2.0);
        backend.pump_events();

        let got = log.borrow();
        assert_eq!(got.visible, vec![false, true]);
        assert_eq!(got.bg, vec![(16, 32, 48, 255)]);
        assert_eq!(got.bounds, vec![(Some(rect), 2.0), (None, 2.0)]);
        assert_eq!(got.pumps, 1);
    }
}
