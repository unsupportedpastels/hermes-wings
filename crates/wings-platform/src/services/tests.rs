//! What the tests of this computer's use by agents share. Commands are harmless and stay in a
//! scratch folder of their own.
use std::path::PathBuf;

/// A folder that is gone when the test ends.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let name = format!("wings-device-{}", uuid::Uuid::new_v4().simple());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        // On Windows that would be a `\\?\` path, which programs cannot start in.
        let real = if cfg!(windows) {
            dir
        } else {
            dir.canonicalize().unwrap()
        };
        Self(real)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Git Bash, as the app finds it. These tests need it, and say so when it is missing.
#[cfg(windows)]
pub(super) fn git_bash() -> PathBuf {
    let shell = super::device_host::find_shell();
    shell.expect("these tests need Git for Windows")
}

/// Whether the process with this Windows number has ended.
#[cfg(windows)]
pub(super) fn gone(pid: &str) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let pid: u32 = pid.trim().parse().expect("a process number");
    // SAFETY: The handle is live until it is closed, once.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        // Its handle says so a moment after its job no longer counts it.
        let running = WaitForSingleObject(process, 250) == WAIT_TIMEOUT;
        let _ = CloseHandle(process);
        !running
    }
}

#[cfg(unix)]
/// Before a program and its arguments: runs it in a session of its own, under the same number.
/// macOS has no `setsid`.
pub(super) const LEADER: &str = "/usr/bin/perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV'";

#[cfg(unix)]
/// Whether the process `pid` has ended. Fails when that cannot be seen.
pub(super) fn gone(pid: &str) -> bool {
    let pid: u32 = pid.trim().parse().expect("a process number");
    let own = std::process::id();
    let both = format!("{pid},{own}");
    let mut ps = std::process::Command::new("/bin/ps");
    let out = ps.args(["-o", "pid=,stat=", "-p", &both]).output();
    let out = String::from_utf8(out.expect("ps runs").stdout).unwrap();
    let state = |wanted: u32| {
        let rows = out.lines().filter_map(|row| row.trim().split_once(' '));
        let mut rows = rows.filter(|(number, _)| number.parse() == Ok(wanted));
        rows.next().map(|(_, state)| state.trim().to_owned())
    };
    assert!(state(own).is_some(), "ps does not show processes: {out:?}");
    state(pid).is_none_or(|state| state.starts_with('Z'))
}

#[cfg(unix)]
/// Sends a signal to one process a test started.
pub(super) fn signal(name: &str, pid: u32) {
    let mut kill = std::process::Command::new("/bin/kill");
    let sent = kill.args([format!("-{name}"), pid.to_string()]).status();
    assert!(sent.expect("kill runs").success());
}
