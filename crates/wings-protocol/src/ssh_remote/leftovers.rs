//! The private folders that hold the shared logins, and cleaning up after a
//! Wings that crashed. Each folder has a file that its Wings keeps locked. The
//! system drops the lock when that process ends, however it ends.

#[cfg(unix)]
use super::target::base_options;
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::io::Read;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PREFIX: &str = "hwssh-";
const LOCK: &str = "wings";
const MARK: &str = "hermes-wings ssh\n";
const EXIT_WAIT: Duration = Duration::from_secs(2);

fn bases() -> Vec<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let all = [runtime, Some(std::env::temp_dir()), Some("/tmp".into())];
    all.into_iter()
        .flatten()
        .filter(|b| b.is_absolute())
        .collect()
}
/// Locked first and marked second, so nobody takes a new folder for an old one.
fn claim(dir: &Path) -> std::io::Result<File> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(LOCK))?;
    file.try_lock()?;
    file.write_all(MARK.as_bytes())?;
    Ok(file)
}

#[cfg(unix)]
fn private_folder() -> std::fs::DirBuilder {
    let mut make = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    make
}

/// The user's temporary folder is private already on Windows.
#[cfg(not(unix))]
fn private_folder() -> std::fs::DirBuilder {
    std::fs::DirBuilder::new()
}

/// A new private folder, short enough for a socket path (104 bytes on macOS),
/// and the lock that says it is in use.
pub(super) fn control_dir() -> std::io::Result<(PathBuf, File)> {
    let name = format!("{PREFIX}{:016x}", rand::random::<u64>());
    let mut last = std::io::Error::other("no folder for the ssh control socket");
    for base in bases() {
        let dir = base.join(&name);
        // `ssh` first binds `<path>.<16 characters>`.
        if dir.as_os_str().len() + "/c.0123456789abcdef".len() > 103 {
            continue;
        }
        // Fails when the name exists, so nobody can plant the folder.
        match private_folder().create(&dir).and_then(|()| claim(&dir)) {
            Ok(lock) => return Ok((dir, lock)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Runs a request to a login on this device, which answers at once.
pub(super) fn ask(mut cmd: Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else { return };
    let end = Instant::now() + EXIT_WAIT;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ends the logins that a crashed Wings left behind, without waiting.
pub fn clean_leftovers() {
    #[cfg(unix)]
    std::thread::spawn(|| sweep(&bases(), &super::ssh_binary()));
}

/// Only folders that Wings made, that belong to this user, and whose Wings is
/// gone. A folder in use is still locked.
#[cfg(unix)]
pub(super) fn sweep(bases: &[PathBuf], ssh: &Path) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    // The standard library cannot name this user; a folder made here can.
    let Ok((probe, _lock)) = control_dir() else {
        return;
    };
    let user = std::fs::symlink_metadata(&probe).map(|m| m.uid()).ok();
    let _ = std::fs::remove_dir_all(&probe);
    let Some(user) = user else { return };
    let ours = |path: &Path| {
        let meta = std::fs::symlink_metadata(path).ok();
        meta.filter(|m| m.uid() == user)
    };
    for entry in bases.iter().filter_map(|b| b.read_dir().ok()).flatten() {
        let Ok(dir) = entry.map(|e| e.path()) else {
            continue;
        };
        let name = dir.file_name().and_then(|n| n.to_str());
        let id = name.and_then(|n| n.strip_prefix(PREFIX));
        let named = id.is_some_and(|i| i.len() == 16 && i.bytes().all(|b| b.is_ascii_hexdigit()));
        let private = |m: std::fs::Metadata| m.is_dir() && m.mode() & 0o777 == 0o700;
        if !named || !ours(&dir).is_some_and(private) {
            continue;
        }
        let lock = dir.join(LOCK);
        if !ours(&lock).is_some_and(|m| m.is_file()) {
            continue;
        }
        let Ok(mut lock) = File::open(lock) else {
            continue;
        };
        let mut mark = String::new();
        let read = |f: &mut File, to: &mut String| f.take(64).read_to_string(to).is_ok();
        if lock.try_lock().is_err() || !read(&mut lock, &mut mark) || mark != MARK {
            continue;
        }
        let socket = dir.join("c");
        if ours(&socket).is_some_and(|m| m.file_type().is_socket()) {
            let mut cmd = Command::new(ssh);
            // No config file and no real host: the socket alone decides.
            cmd.args(["-F", "none", "-O", "exit", "-o"]);
            cmd.arg(format!("ControlPath={}", socket.display()));
            cmd.args(base_options(5)).args(["--", "leftover"]);
            ask(cmd);
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                continue; // Still there: the next launch tries again.
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
