//! OS integration: keychain, logging, local time, audio output, completion sound,
//! keep-awake, single-instance locking, and local device services.

pub mod app_log;
pub mod audio_decode;
pub mod audio_in;
pub mod audio_out;
mod audio_ref;
mod audio_track;
#[cfg(windows)]
mod audio_watch;
pub mod bitmap;
pub mod completion_sound;
pub mod crash_record;
pub mod device_flags;
pub mod dir_watch;
pub mod external_terminal;
pub mod file_id;
pub mod font_smoothing;
pub mod gateway_service;
pub mod hermes_home;
pub mod hud;
pub mod idle;
pub mod keep_awake;
pub mod keychain;
#[cfg(windows)]
pub mod local_terminal;
pub mod local_time;
pub mod machine_profile;
pub mod network;
pub mod power;
pub mod protocol;
pub mod safe_save;
pub mod services;
pub mod single_instance;
pub mod spellcheck;
pub mod system_proxy;
pub mod thinking_sound;
pub mod trash;
#[cfg(windows)]
pub mod update_windows;
pub mod voice_capture;
pub mod voice_clean;
#[cfg(test)]
mod voice_sim;
pub mod voice_tuning;
pub mod win_console;
pub mod window_below;

pub use file_id::{FileIdentity, file_identity};
pub use font_smoothing::prefers_reduced_motion;
pub use protocol::{
    ProtocolRegError, ProtocolRegOutcome, ProtocolUnregOutcome, register_protocol,
    register_protocol_for_current_exe, unregister_protocol, unregister_protocol_for_current_exe,
};
pub use trash::{TrashError, deny_real_trash, move_to_trash, real_trash_denied};
pub use win_console::attach_parent_console_if_needed;

use std::sync::atomic::{AtomicBool, Ordering};

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-platform";

static REAL_WEB_VIEW_DENIED: AtomicBool = AtomicBool::new(false);

/// Forbids launching external OS browser/URL handlers for the rest of this process.
///
/// Downstream binary and integration tests should call this (or
/// [`wings_protocol::credentials::deny_os_keychain`]) up front because this library's
/// `cfg(test)` flag is inactive when compiled as a dependency.
pub fn deny_real_web_view() {
    REAL_WEB_VIEW_DENIED.store(true, Ordering::SeqCst);
}

/// Returns `true` when external OS URL launches are forbidden in this process
/// (under `cfg(test)`, after [`deny_real_web_view`], or when the shared
/// [`wings_protocol::credentials::os_keychain_denied`] isolation guard is set).
pub fn real_web_view_denied() -> bool {
    cfg!(test)
        || REAL_WEB_VIEW_DENIED.load(Ordering::SeqCst)
        || wings_protocol::credentials::os_keychain_denied()
}

/// Validates and canonicalizes an external URL, permitting only `http://`, `https://`, and
/// `mailto:` while rejecting NUL bytes, control characters, empty input, and leading `-`.
fn canonical_open_url(url: &str) -> Result<String, String> {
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
    if !lower.starts_with("http://")
        && !lower.starts_with("https://")
        && !lower.starts_with("mailto:")
    {
        return Err("external URL scheme must be http, https, or mailto".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "external URL is malformed".to_owned())?;
    let valid = match parsed.scheme() {
        "http" | "https" => parsed.has_host(),
        "mailto" => !parsed.has_authority() && !parsed.path().trim().is_empty(),
        _ => false,
    };
    if !valid {
        return Err("external URL is missing a valid target".into());
    }
    let canonical = parsed.as_str();
    if canonical.chars().any(|c| c == '\0' || c.is_control()) {
        return Err("external URL contains disallowed control characters".into());
    }
    if parsed.scheme() == "mailto"
        && canonical.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '`')
        })
    {
        return Err("external URL contains disallowed mailto characters".into());
    }
    Ok(canonical.to_owned())
}

#[cfg(any(windows, test))]
fn encode_wide_nul(value: &str) -> Result<Vec<u16>, String> {
    if value.contains('\0') {
        return Err("external URL contains disallowed control characters".into());
    }
    let mut wide: Vec<u16> = value.encode_utf16().collect();
    wide.push(0);
    Ok(wide)
}

#[cfg(any(windows, test))]
const fn shell_execute_succeeded(status: isize) -> bool {
    status > 32
}

#[cfg(windows)]
const SW_SHOWNORMAL: i32 = 1;

#[cfg(windows)]
#[link(name = "shell32")]
// SAFETY: Declaration matches the Win32 `shell32` `ShellExecuteW` ABI in `shellapi.h`.
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut core::ffi::c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> *mut core::ffi::c_void;
}

#[cfg(windows)]
fn open_url_windows(url: &str) -> Result<(), String> {
    let operation = encode_wide_nul("open")?;
    let target = encode_wide_nul(url)?;
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    // SAFETY: The shell runs on a dedicated worker, with no existing COM objects.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
        .ok()
        .map_err(|err| err.to_string())?;
    // SAFETY: `operation` and `target` are NUL-terminated UTF-16 buffers kept alive for the
    // duration of `ShellExecuteW`; unused pointers are null. Per `shellapi.h`, the returned
    // `HINSTANCE` is only an `INT_PTR` status code (`> 32` indicates success).
    let result = unsafe {
        ShellExecuteW(
            core::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            core::ptr::null(),
            core::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // SAFETY: Balance either successful initialization result on this same thread.
    unsafe { CoUninitialize() };
    let status = result as isize;
    if shell_execute_succeeded(status) {
        Ok(())
    } else {
        Err(format!(
            "failed to open external URL (ShellExecuteW {status})"
        ))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_xdg_open_in(path: &std::ffi::OsStr) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("xdg-open"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(unix)]
fn open_url_command_for(bin: &std::path::Path, url: &str) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(bin);
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(target_os = "macos")]
fn open_url_command(url: &str) -> std::process::Command {
    open_url_command_for(std::path::Path::new("/usr/bin/open"), url)
}

/// Validates, canonicalizes, and opens `url` using the OS URL handler.
///
/// Only `http://`, `https://`, and `mailto:` URLs are allowed; NUL bytes, control
/// characters, and leading `-` arguments are rejected. Under [`real_web_view_denied`],
/// validation still runs and valid URLs return `Err("external open disabled in test")`.
/// On Unix, the spawned helper process is reaped via `.status()` on a detached helper
/// thread so the caller never blocks the UI thread or leaves zombie processes behind.
/// On Windows, call only from a worker: `ShellExecuteW` can dispatch window messages.
pub fn open_url_safely(url: &str) -> Result<(), String> {
    let canonical = canonical_open_url(url)?;
    if real_web_view_denied() {
        return Err("external open disabled in test".into());
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "macos")]
        let mut cmd = open_url_command(&canonical);
        #[cfg(not(target_os = "macos"))]
        let mut cmd = {
            let path = std::env::var_os("PATH")
                .ok_or_else(|| "external URL opener (xdg-open) was not found".to_owned())?;
            let bin = find_xdg_open_in(&path)
                .ok_or_else(|| "external URL opener (xdg-open) was not found".to_owned())?;
            open_url_command_for(&bin, &canonical)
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
        open_url_windows(&canonical)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = canonical;
        Err("external open unsupported on this platform".into())
    }
}

/// Returns the active compile-time OS identifier.
pub const fn target_os() -> &'static str {
    std::env::consts::OS
}

#[cfg(test)]
mod tests {
    use super::{
        CRATE_NAME, canonical_open_url, deny_real_web_view, encode_wide_nul, open_url_safely,
        real_web_view_denied, shell_execute_succeeded, target_os,
    };

    #[test]
    fn platform_stub_reports_os() {
        assert_eq!(CRATE_NAME, "wings-platform");
        assert!(!target_os().is_empty());
    }

    #[test]
    fn open_url_safely_rejects_disallowed_inputs_and_respects_test_guard() {
        deny_real_web_view();
        assert!(real_web_view_denied());

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "FILE:///Applications/Calculator.app",
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://example.com/file",
            "hermes://open",
            "http:example.com",
            "https:/example.com",
            "http://",
            "https://",
            "mailto:",
            "mailto:   ",
            "-a Calculator",
            "-https://example.com",
            "  --help",
            "https://example.com/\0foo",
            "\0https://example.com",
            "https://example.com\n",
            "https://example.com\r",
            "https://example.com\t",
            "https://example.com/\x07",
            "https://example.com/\x1b",
            "https://example.com/\x7f",
            "https://example.com/\u{0085}",
        ] {
            let Err(err) = open_url_safely(bad) else {
                panic!("expected rejection for {bad:?}");
            };
            assert_ne!(
                err, "external open disabled in test",
                "invalid URL {bad:?} must fail validation before the test guard"
            );
        }

        for good in [
            "http://example.com",
            "https://example.com/docs?a=1&b=2#top",
            "  HTTPS://Example.COM/path  ",
            "http://127.0.0.1:8080/health",
            "mailto:support@example.com",
            "MAILTO:support@example.com?subject=Hello",
        ] {
            assert_eq!(
                open_url_safely(good),
                Err("external open disabled in test".to_owned()),
                "valid URL {good:?} should pass validation and stop at test guard"
            );
        }

        #[cfg(target_os = "macos")]
        {
            let cmd = super::open_url_command("https://example.com/");
            assert_eq!(cmd.get_program(), "/usr/bin/open");
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["https://example.com/"]);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let bin = std::path::Path::new("/usr/bin/xdg-open");
            let cmd = super::open_url_command_for(bin, "https://example.com/");
            assert_eq!(cmd.get_program(), bin);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["https://example.com/"]);
        }
    }

    #[test]
    fn open_url_canonicalizes_and_encodes_wide_nul() {
        let canonical = canonical_open_url("  HTTPS://Example.COM/a b?x=1&y=\"q\"^r|s  ")
            .expect("valid URL with space and shell metacharacters");
        assert_eq!(canonical, "https://example.com/a%20b?x=1&y=%22q%22^r|s");
        assert_eq!(
            canonical_open_url("https://example.com/a%20b?x=1&y=2").as_deref(),
            Ok("https://example.com/a%20b?x=1&y=2")
        );
        let path_meta =
            canonical_open_url("https://example.com/a\"b^c|d").expect("path metacharacters");
        assert!(
            path_meta.contains("%22"),
            "quote must be encoded: {path_meta}"
        );
        assert!(
            canonical_open_url("https://example.com/\0bad").is_err(),
            "embedded NUL must fail canonical_open_url"
        );

        let wide = encode_wide_nul(&canonical).expect("encode canonical URL");
        assert_eq!(wide.last().copied(), Some(0));
        assert!(!wide[..wide.len() - 1].contains(&0));
        let decoded = String::from_utf16(&wide[..wide.len() - 1]).expect("valid UTF-16");
        assert_eq!(decoded, canonical);

        assert_eq!(
            encode_wide_nul("open").expect("encode verb"),
            vec![
                u16::from(b'o'),
                u16::from(b'p'),
                u16::from(b'e'),
                u16::from(b'n'),
                0
            ]
        );
        let unicode = encode_wide_nul("café🚀").expect("encode non-ASCII");
        assert_eq!(unicode.last().copied(), Some(0));
        assert!(!unicode[..unicode.len() - 1].contains(&0));
        assert_eq!(
            String::from_utf16(&unicode[..unicode.len() - 1]).expect("valid UTF-16"),
            "café🚀"
        );

        for bad in ["\0", "open\0", "https://example.com/\0foo"] {
            assert!(
                encode_wide_nul(bad).is_err(),
                "expected NUL rejection for {bad:?}"
            );
        }

        assert!(!shell_execute_succeeded(-1));
        assert!(!shell_execute_succeeded(0));
        assert!(!shell_execute_succeeded(32));
        assert!(shell_execute_succeeded(33));

        #[cfg(target_os = "macos")]
        {
            let cmd = super::open_url_command(&canonical);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), [canonical.as_str()]);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let bin = std::path::Path::new("/usr/bin/xdg-open");
            let cmd = super::open_url_command_for(bin, &canonical);
            assert_eq!(cmd.get_program(), bin);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), [canonical.as_str()]);
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn find_xdg_open_skips_relative_non_executable_and_dirs() {
        use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

        let root = std::env::temp_dir().join(format!("wings-url-path-{}", uuid::Uuid::new_v4()));
        let subdir_holder = root.join("dir_holder");
        let nonexec_dir = root.join("nonexec");
        let exec_dir = root.join("exec");
        fs::create_dir_all(subdir_holder.join("xdg-open")).unwrap();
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
            subdir_holder.clone(),
            nonexec_dir.clone(),
            exec_dir,
        ])
        .unwrap();
        assert_eq!(super::find_xdg_open_in(&joined), Some(exec.clone()));

        let cmd = super::open_url_command_for(&exec, "mailto:support@example.com");
        assert_eq!(cmd.get_program(), exec);
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["mailto:support@example.com"]
        );

        let missing =
            std::env::join_paths([PathBuf::from("."), subdir_holder, nonexec_dir]).unwrap();
        assert_eq!(super::find_xdg_open_in(&missing), None);
        assert_eq!(super::find_xdg_open_in(std::ffi::OsStr::new("")), None);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn open_url_safely_rejects_or_encodes_unsafe_mailto_characters() {
        deny_real_web_view();
        for bad in [
            "mailto:a b@example.com",
            "mailto:a\"b@example.com",
            "mailto:a\" --evil@example.com",
            "mailto:a'b@example.com",
            "mailto:support@example.com?subject=it's",
            "mailto:a<b>@example.com",
            "mailto:a\\b@example.com",
            "mailto:a`b@example.com",
            "mailto:a\nb@example.com",
            "mailto:a\rb@example.com",
            "mailto:a\tb@example.com",
            "mailto:a\0b@example.com",
            "mailto:a\x1bb@example.com",
            "mailto://evil.example/a@b",
            "mailto://evil.example",
        ] {
            let Err(err) = open_url_safely(bad) else {
                panic!("expected rejection for {bad:?}");
            };
            assert!(
                err.starts_with("external URL"),
                "expected validation error for {bad:?}, got {err:?}"
            );
        }
        for raw in [
            "mailto:support@example.com?subject=Hello World&x=\"q\"",
            "mailto:a\u{00a0}b@example.com",
        ] {
            let encoded = canonical_open_url(raw).expect("mailto should percent-encode safely");
            assert!(
                !encoded
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'')),
                "encoded mailto must not retain raw unsafe chars: {encoded:?}"
            );
        }
        assert_eq!(
            canonical_open_url("  MAILTO:support@example.com?subject=Hi%20there  ").as_deref(),
            Ok("mailto:support@example.com?subject=Hi%20there")
        );
    }
}
