//! Windows parent-console attachment helpers for GUI-subsystem CLI invocations.
//!
//! Release builds of `hermes-wings` target the `windows` subsystem on Windows so
//! double-clicking the executable does not open a blank console window. When a
//! CLI flag or argument error needs stdout or stderr, call
//! [`attach_parent_console_if_needed`] before writing output. Already-connected
//! handles (such as redirected files, pipes, or an existing console) are left
//! untouched.

/// Only a normal, non-elevated process may start the source updater.
#[cfg(windows)]
pub fn elevated() -> bool {
    // SAFETY: IsUserAnAdmin takes no arguments and checks the calling token.
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

const CONSOLE_FLAGS: &[&str] = &[
    "-h",
    "--help",
    "-V",
    "--version",
    "--list-states",
    "--check-startup",
];

const VALUE_FLAGS: &[&str] = &[
    "--gateway",
    "--token-env",
    "--webapp-dir",
    "--fonts-dir",
    "--state",
    "--size",
    "--exit-after-ms",
    "--theme",
    "--skin",
];

/// Returns `true` when `args` (excluding `argv[0]`) contains a CLI flag that
/// prints to stdout or stderr (`-h`, `--help`, `-V`, `--version`,
/// `--list-states`, or `--check-startup`), skipping separate value tokens for
/// known value-taking options.
pub fn needs_console_for_args<S: AsRef<str>>(args: &[S]) -> bool {
    let mut skip_next = false;
    for raw in args {
        let arg = raw.as_ref();
        if skip_next {
            skip_next = false;
            continue;
        }
        if VALUE_FLAGS.contains(&arg) {
            skip_next = true;
            continue;
        }
        if CONSOLE_FLAGS.contains(&arg) {
            return true;
        }
    }
    false
}

/// Returns `true` when a Windows GUI-subsystem process should attach to its
/// parent console.
///
/// Skips attachment for non-CLI launches or when either stdout or stderr is
/// already connected to a valid handle (redirected file, pipe, or console).
#[cfg(any(windows, test))]
const fn should_attach_console(
    needs_console: bool,
    stdout_connected: bool,
    stderr_connected: bool,
) -> bool {
    needs_console && !stdout_connected && !stderr_connected
}

#[cfg(windows)]
fn has_valid_std_handle(std_handle: windows::Win32::System::Console::STD_HANDLE) -> bool {
    use windows::Win32::Storage::FileSystem::{
        FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType,
    };
    use windows::Win32::System::Console::GetStdHandle;

    // SAFETY: `GetStdHandle` queries the process standard-handle table for a
    // fixed `STD_HANDLE` selector without taking ownership or mutating memory;
    // `windows` maps null and `INVALID_HANDLE_VALUE` to `Err`.
    let handle = unsafe { GetStdHandle(std_handle) };
    let Ok(handle) = handle else {
        return false;
    };
    // SAFETY: `handle` was returned as non-null and non-invalid by
    // `GetStdHandle`, and `GetFileType` only inspects the handle without
    // closing or mutating it.
    let file_type = unsafe { GetFileType(handle) };
    matches!(file_type, FILE_TYPE_CHAR | FILE_TYPE_DISK | FILE_TYPE_PIPE)
}

/// Attaches the calling process to its parent process's console on Windows when
/// `needs_console` is `true` and neither stdout nor stderr is already bound to a
/// valid file, pipe, or character device.
///
/// Call this before the first write to stdout or stderr on CLI paths in
/// GUI-subsystem builds, and flush stdout and stderr before exiting. Attachment
/// failures (such as launching without a parent console) are ignored so the
/// process continues cleanly. On non-Windows platforms this is a no-op.
pub fn attach_parent_console_if_needed(needs_console: bool) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        };

        if !needs_console {
            return;
        }
        let stdout_connected = has_valid_std_handle(STD_OUTPUT_HANDLE);
        let stderr_connected = has_valid_std_handle(STD_ERROR_HANDLE);
        if !should_attach_console(needs_console, stdout_connected, stderr_connected) {
            return;
        }
        // SAFETY: `AttachConsole` takes only a process-ID selector; passing
        // `ATTACH_PARENT_PROCESS` has no pointer or lifetime preconditions and
        // is invoked only before CLI output when stdout and stderr are unbound.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    #[cfg(not(windows))]
    {
        let _ = needs_console;
    }
}

#[cfg(test)]
mod tests {
    use super::{attach_parent_console_if_needed, needs_console_for_args, should_attach_console};

    #[test]
    fn needs_console_for_args_matches_cli_output_flags() {
        let empty: [&str; 0] = [];
        assert!(!needs_console_for_args(&empty));

        for flag in [
            "-h",
            "--help",
            "-V",
            "--version",
            "--list-states",
            "--check-startup",
        ] {
            assert!(
                needs_console_for_args(&[flag]),
                "expected console for {flag}"
            );
            assert!(
                needs_console_for_args(&["--fixture", flag]),
                "expected console for --fixture {flag}"
            );
        }

        assert!(needs_console_for_args(&[
            String::from("--fixture"),
            String::from("golden.json"),
            String::from("--check-startup"),
        ]));
        assert!(needs_console_for_args(&["-psn_0_12345", "--help"]));
        assert!(needs_console_for_args(&["--state=foo", "--version"]));
        assert!(needs_console_for_args(&["--skin=noir", "-h"]));
        assert!(needs_console_for_args(&[
            "--state",
            "--help",
            "--check-startup",
        ]));

        for gui_args in [
            &["--no-single-instance"][..],
            &["--fixture"][..],
            &["--fixture", "golden.json"][..],
            &["--theme", "light"][..],
            &["--skin=portal"][..],
            &["--size", "1280x720"][..],
            &["--exit-after-ms", "100"][..],
            &["hermes://open"][..],
            &["--state"][..],
            &["--gateway", "--version"][..],
            &["--token-env", "-V"][..],
            &["--webapp-dir", "--help"][..],
            &["--fonts-dir", "--check-startup"][..],
            &["--state", "--help"][..],
            &["--size", "--list-states"][..],
            &["--exit-after-ms", "-h"][..],
            &["--theme", "--help"][..],
            &["--skin", "--help"][..],
        ] {
            assert!(
                !needs_console_for_args(gui_args),
                "did not expect console for {gui_args:?}"
            );
        }
    }

    #[test]
    fn should_attach_console_skips_gui_and_connected_handles() {
        assert!(should_attach_console(true, false, false));
        assert!(!should_attach_console(true, true, false));
        assert!(!should_attach_console(true, false, true));
        assert!(!should_attach_console(true, true, true));
        assert!(!should_attach_console(false, false, false));
        assert!(!should_attach_console(false, true, false));
        assert!(!should_attach_console(false, false, true));
        assert!(!should_attach_console(false, true, true));
    }

    #[test]
    fn attach_parent_console_if_needed_is_safe_to_call() {
        attach_parent_console_if_needed(false);
        attach_parent_console_if_needed(true);
    }
}
