//! Linux keep-awake: a `systemd-inhibit --what=idle:sleep` child held for as long as the
//! blocker is wanted, killed on release.
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Child;
#[cfg(not(test))]
use std::process::{Command, Stdio};

fn find_binary_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn find_binaries_in(path: &OsStr) -> Option<(PathBuf, PathBuf)> {
    Some((
        find_binary_in(path, "systemd-inhibit")?,
        find_binary_in(path, "sleep")?,
    ))
}

#[cfg(not(test))]
fn binaries() -> Option<(PathBuf, PathBuf)> {
    let path = std::env::var_os("PATH")?;
    find_binaries_in(&path)
}

#[cfg(not(test))]
pub(super) fn available() -> bool {
    binaries().is_some()
}

#[derive(Default)]
pub(super) struct Inhibitor {
    child: Option<Child>,
}

impl super::PowerBlocker for Inhibitor {
    fn start(&mut self) -> bool {
        #[cfg(test)]
        panic!("real systemd-inhibit reached in a test; use RecordingBlocker");
        #[cfg(not(test))]
        {
            if crate::real_web_view_denied() {
                return false;
            }
            if let Some(child) = self.child.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    return true;
                }
                self.child = None;
            }
            let Some((bin, sleep_bin)) = binaries() else {
                return false;
            };
            self.child = Command::new(bin)
                .args([
                    "--what=idle:sleep",
                    "--who=Hermes",
                    "--why=Keep computer awake",
                    "--mode=block",
                ])
                .arg(sleep_bin)
                .arg("infinity")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
            self.child.is_some()
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Inhibitor {
    fn drop(&mut self) {
        super::PowerBlocker::stop(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn find_binary_skips_relative_dirs_and_non_executable_files() {
        let root = std::env::temp_dir().join(format!("wings-ka-path-{}", uuid::Uuid::new_v4()));
        let nonexec_dir = root.join("nonexec");
        let exec_dir = root.join("exec");
        fs::create_dir_all(&nonexec_dir).unwrap();
        fs::create_dir_all(&exec_dir).unwrap();

        let nonexec = nonexec_dir.join("systemd-inhibit");
        fs::write(&nonexec, b"nope").unwrap();
        fs::set_permissions(&nonexec, fs::Permissions::from_mode(0o644)).unwrap();

        let exec = exec_dir.join("systemd-inhibit");
        fs::write(&exec, b"ok").unwrap();
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).unwrap();

        let sleep_dir_trap = nonexec_dir.join("sleep");
        fs::create_dir(&sleep_dir_trap).unwrap();
        fs::set_permissions(&sleep_dir_trap, fs::Permissions::from_mode(0o755)).unwrap();

        let joined = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("relative/bin"),
            nonexec_dir.clone(),
            exec_dir.clone(),
        ])
        .unwrap();
        assert_eq!(
            find_binary_in(&joined, "systemd-inhibit"),
            Some(exec.clone())
        );
        assert_eq!(find_binaries_in(&joined), None, "sleep missing");

        let sleep_nonexec = exec_dir.join("sleep");
        fs::write(&sleep_nonexec, b"nope").unwrap();
        fs::set_permissions(&sleep_nonexec, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(find_binaries_in(&joined), None, "non-executable sleep");

        fs::set_permissions(&sleep_nonexec, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_binaries_in(&joined), Some((exec, sleep_nonexec)));
        let _ = fs::remove_dir_all(root);
    }
}
