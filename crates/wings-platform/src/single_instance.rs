//! One running Hermes Wings per config folder, matching Hermes Desktop's single-instance lock.
//!
//! Hermes Desktop takes a single-instance lock on its `userData` folder; a launch that loses the
//! lock exits 0 after handing its argv to the running app, whose second-instance handler logs the
//! relaunch and restores + focuses the main window, or re-creates it when it is gone.
//!
//! Wings does the same, scoped to its config folder (so QA runs with their own folder stay
//! independent):
//! - [`LOCK_FILE_NAME`] is an advisory `flock` (std `File::try_lock`) held for the process
//!   lifetime. The OS drops it when the process dies, so a crash never leaves a stale lock.
//!   The file is created `0600` by `open(2)` itself with `O_EXCL`, which never follows a
//!   symlink; an existing file must be a regular file whose opened inode matches the `lstat`
//!   of its path, so a planted symlink is refused.
//! - The holder listens on [`SOCKET_FILE_NAME`] in the canonical config folder, or, when that
//!   path would not fit `sun_path` (103 usable bytes on macOS), on a hashed name in a short
//!   per-user runtime folder: `$XDG_RUNTIME_DIR/hermes-wings` on Linux,
//!   `$TMPDIR/hermes-wings` on macOS (launchd's per-user `0700` folder), else
//!   `/tmp/hermes-wings-<uid>`. A candidate that is missing or fails the owner/mode checks
//!   falls through to the next. Dead sockets a crash left in the runtime folder are swept
//!   under its folder-wide `.lock`, shared by every config folder that uses it. Each runtime
//!   socket carries a companion `<name>.sock.lock` flock recording its `(dev, ino)` and held
//!   for the owner's lifetime, so `ECONNREFUSED` alone (which macOS XNU also returns for a
//!   live socket with a full accept backlog) is never proof of death. Legacy sockets without a
//!   matching companion lock are kept on macOS unless the kernel's `net.local.stream.pcblist`
//!   snapshot cleanly succeeds and lists no live PCB for the path or its staging dir; any
//!   ambiguous state counts as alive. Probing waits at most 200 ms per socket, with a 1 s
//!   total probing budget and at most 8 parked probe threads. The socket is bound inside a fresh
//!   `0700` staging folder, narrowed to `0600`, and only then renamed into place, so it is never
//!   visible with a wider mode whatever the umask. `rename(2)` replaces a stale socket left by
//!   a crash (or anything else at that name) without following a symlink. Staging folders a
//!   crash left behind are swept under the lock.
//! - The lock guard is held by the caller (e.g. a thin GPUI `Global` wrapper in `wings-app`)
//!   for the whole run, never in the receive loop, so a missing socket can never release the
//!   lock early.
//! - A second launch tries each usable socket place in order (in place, then each runtime
//!   folder) and connects (only to a socket owned by the lock file's owner), sends [`Handoff`],
//!   waits up to 5 s for the ack and exits 0. The running instance accepts only that exact
//!   JSON shape, at most [`MAX_HANDOFF_BYTES`], within a 2 s total deadline per connection,
//!   so one idle client cannot outlast a real launch's wait. At most [`HANDOFF_QUEUE`]
//!   handoffs wait for the app; beyond that a launch is refused without an ack. An undelivered
//!   handoff is logged to `desktop.log` after one more try at the lock.
//!
//! Unix and Windows: Unix uses the advisory `flock` and domain-socket handoff described above;
//! Windows uses a per-session named mutex (`Local\hermes-wings-instance-<hash>`) and an
//! owner/session-verified one-way inbound named pipe (`\\.\pipe\hermes-wings-handoff-<hash>`)
//! keyed by the normalized canonical config folder, user SID, and session ID (both with protected
//! owner-only DACLs, and no 2-byte ack). On other platforms Wings keeps no lock, because a second
//! launch must never exit silently without a way to reach the running window.

use serde::{Deserialize, Serialize};

/// Advisory lock file. Distinct from the drafts lock (`<drafts file>.lock`).
pub const LOCK_FILE_NAME: &str = "wings-instance.lock";
/// Local handoff socket of the lock holder.
pub const SOCKET_FILE_NAME: &str = "wings-instance.sock";
/// Size cap for one handoff message, in bytes.
pub const MAX_HANDOFF_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const ACK: &[u8; 2] = b"ok";
/// Handoffs that may wait for the app at once; a full queue refuses the next launch.
pub const HANDOFF_QUEUE: usize = 16;

/// What a second launch hands to the running instance: its argv, the field Hermes Desktop's
/// second-instance handler reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub argv: Vec<String>,
}

impl Handoff {
    pub fn from_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Self {
        let argv = args
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        Self { argv }
    }

    /// Wire form. An argv too large for the cap is dropped (the window is still focused).
    pub fn encode(&self) -> Vec<u8> {
        match serde_json::to_vec(self) {
            Ok(bytes) if bytes.len() <= MAX_HANDOFF_BYTES => bytes,
            _ => br#"{"argv":[]}"#.to_vec(),
        }
    }

    /// Strict parse: exactly `{"argv":[string...]}`, no other field, nothing trailing, within
    /// the size cap.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_HANDOFF_BYTES {
            return None;
        }
        serde_json::from_slice(bytes).ok()
    }

    /// Whether the argv carries a `hermes://` link (for the relaunch log line `deepLink=yes|no`).
    pub fn has_deep_link(&self) -> bool {
        self.argv.iter().any(|a| a.starts_with("hermes://"))
    }
}

/// Format the relaunch line written by the running instance when handling a second launch.
pub fn relaunch_log_line(handoff: &Handoff) -> String {
    format!(
        "[second-instance] relaunch (deepLink={})",
        if handoff.has_deep_link() { "yes" } else { "no" }
    )
}

#[cfg(unix)]
mod unix_accept;
#[cfg(unix)]
mod unix_lock;
#[cfg(unix)]
mod unix_places;
#[cfg(unix)]
mod unix_sweep;

#[cfg(unix)]
pub use unix_lock::*;
#[cfg(unix)]
pub use unix_places::*;
#[cfg(unix)]
pub use unix_sweep::*;

#[cfg(all(test, unix))]
mod tests;

#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
pub use windows::*;
