//! The small shell beside a script that ends it when this app dies without doing so.
//!
//! It learns the script's number and mark over a socket, not from its arguments or environment, so
//! that it does not itself look like a part of the script. macOS hides the environment of Apple's
//! own programs, and with it the mark, so the app also names each process that left the script's
//! group, with the start time *the app* saw. The guard only ends a number that still has that start
//! time. macOS shows whole seconds there; numbers are given out in turn, so for a stranger to match
//! all of them would have to be used up within one second.
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};

const SCRIPT: &str = include_str!("device_guard.sh");
/// More processes than this outside the group are not named.
const MAX_TOLD: usize = 4096;

pub(super) struct Guard {
    child: Child,
    /// It never blocks. The guard acts when this end closes.
    line: UnixStream,
    /// What did not fit yet. Nothing new is added before it is sent.
    owed: Vec<u8>,
    /// Whom the guard knows, by number and start time.
    told: HashMap<i32, u64>,
}

impl Guard {
    /// Starts one that knows no script yet. `shell` is a Bash.
    pub(super) fn start(shell: &OsStr) -> std::io::Result<Self> {
        let (line, input) = UnixStream::pair()?;
        line.set_nonblocking(true)?;
        let mut cmd = Command::new(shell);
        // Bash takes a socket as input for a remote login and would read the user's `.bashrc`.
        cmd.args(["--norc", "-c", SCRIPT])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .current_dir("/")
            .stdin(OwnedFd::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        super::lead(&mut cmd);
        Ok(Self {
            child: cmd.spawn()?,
            line,
            owed: Vec::new(),
            told: HashMap::new(),
        })
    }

    /// Names the script it guards. Comes first.
    pub(super) fn watch(&mut self, pid: i32, mark: &str) {
        self.owed = format!("{pid} {mark}\n").into_bytes();
        self.send();
    }

    /// Whether it ended, which it does not do while this app lives unless somebody ends it.
    pub(super) fn has_ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// Names the living processes outside the script's group, all of them each time.
    pub(super) fn tell(&mut self, left: impl Iterator<Item = (i32, u64)>) {
        if !self.send() {
            return;
        }
        let left: HashMap<i32, u64> = left.collect();
        let mut news = String::new();
        self.told.retain(|pid, started| {
            let stays = left.get(pid) == Some(started);
            if !stays {
                let _ = writeln!(news, "{pid}");
            }
            stays
        });
        for (pid, started) in left {
            if self.told.len() < MAX_TOLD && self.told.insert(pid, started).is_none() {
                let _ = writeln!(news, "{pid} {started}");
            }
        }
        self.owed = news.into_bytes();
        self.send();
    }

    /// Sends what fits now. `true` when nothing is left. A guard that is gone takes nothing.
    fn send(&mut self) -> bool {
        while !self.owed.is_empty() {
            match self.line.write(&self.owed) {
                Ok(0) => return false,
                Ok(count) => drop(self.owed.drain(..count)),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }
}

impl Drop for Guard {
    /// Ends it before its input closes, so that it does nothing.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
impl Guard {
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// What it sees when this app is gone.
    fn hang_up(&mut self) {
        let _ = self.line.shutdown(std::net::Shutdown::Both);
        assert!(self.child.wait().unwrap().code().is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::super::imp;
    use super::*;
    use crate::services::tests::{gone, signal};
    use std::time::{Duration, Instant};

    /// No process and no group has this number.
    const NOBODY: i32 = 99_999_999;

    fn sleeper() -> (Child, i32, u64) {
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let all = imp::processes();
        let own = all.iter().find(|p| p.pid == pid).expect("listed");
        (child, pid, own.told_start())
    }

    #[test]
    fn it_ends_whom_it_was_told_about_and_never_a_stranger_with_the_same_number() {
        let mut guard = Guard::start("/bin/bash".as_ref()).unwrap();
        guard.watch(NOBODY, "WINGS_DEVICE_RUN=nobody");
        let [mut own, mut reused, mut over, mut unknown] = [(); 4].map(|()| sleeper());
        guard.tell([(own.1, own.2), (over.1, over.2)].into_iter());
        // `reused` had that number a while ago, and `over` no longer counts.
        guard.tell([(own.1, own.2), (reused.1, reused.2 - 1)].into_iter());
        guard.hang_up();
        let ended = [&own, &reused, &over, &unknown].map(|p| gone(&p.1.to_string()));
        for child in [&mut own.0, &mut reused.0, &mut over.0, &mut unknown.0] {
            let _ = child.kill();
            child.wait().unwrap();
        }
        assert_eq!(ended, [true, false, false, false]);
    }

    #[test]
    fn a_guard_that_does_not_read_or_is_gone_never_holds_the_app_up() {
        let mut guard = Guard::start("/bin/bash".as_ref()).unwrap();
        guard.watch(NOBODY, "WINGS_DEVICE_RUN=nobody");
        signal("STOP", guard.pid());
        let start = Instant::now();
        for round in 0..200_u64 {
            guard.tell((2_i32..9000).map(|pid| (pid, round)));
        }
        assert!(!guard.owed.is_empty(), "it was not full");
        assert!(guard.told.len() <= MAX_TOLD && guard.owed.len() < MAX_TOLD * 64);
        signal("KILL", guard.pid());
        while !guard.has_ended() {
            std::thread::sleep(Duration::from_millis(5));
        }
        guard.tell([(2, 2)].into_iter());
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
