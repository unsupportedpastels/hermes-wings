//! Which commands were already started, so that none starts twice.
//!
//! The gateway names each command. After a refused grant it asks again and sends the *same*
//! command, and grants are gone after a restart, so only a file can tell a repeat from a new one.
//! A line is on disk before its command starts. It holds a hash and a time, never a command.
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// How long a started command is remembered at least. The gateway gives up on a command soon
/// after its own time limit, so twice that limit is remembered too.
const KEEP: Duration = Duration::from_secs(6 * 60 * 60);

pub(super) struct Ledger {
    path: Option<PathBuf>,
    file: Option<File>,
    /// Hash and when it may be forgotten, in seconds since 1970.
    seen: HashMap<String, u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Claim {
    New,
    Repeat,
    /// It could not be written down, so it must not start.
    Unsaved,
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

fn hash(machine: &str, exec_id: &str) -> String {
    let mut sha = Sha256::new();
    sha.update(machine.as_bytes());
    sha.update([0]);
    sha.update(exec_id.as_bytes());
    let digest = sha.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn parse(line: &str) -> Option<(String, u64)> {
    let (hash, until) = line.split_once(' ')?;
    let real = hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    Some((hash.to_owned(), until.parse().ok().filter(|_| real)?))
}

impl Ledger {
    /// Opens the file next to the settings. The flag is `true` when what it knew is lost: it is
    /// missing or unreadable.
    pub(super) fn open(path: Option<PathBuf>) -> (Self, bool) {
        let mut ledger = Self {
            path,
            file: None,
            seen: HashMap::new(),
        };
        let Some(path) = &ledger.path else {
            return (ledger, false);
        };
        let Ok(bytes) = crate::app_log::read_regular_limited(path, MAX_BYTES) else {
            return (ledger, true);
        };
        let text = String::from_utf8_lossy(&bytes);
        // A crash can cut the last line short. Its command never started.
        let whole = text.rfind('\n').map_or("", |end| &text[..end]);
        for line in whole.lines() {
            let Some((hash, until)) = parse(line) else {
                ledger.seen.clear();
                return (ledger, true);
            };
            ledger.seen.insert(hash, until);
        }
        (ledger, false)
    }

    /// Drops what may be forgotten and opens the file for appending.
    fn rewrite(&mut self) -> std::io::Result<()> {
        let now = now();
        self.seen.retain(|_, until| *until > now);
        let Some(path) = &self.path else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let lines = self.seen.iter().map(|(h, until)| format!("{h} {until}\n"));
        crate::app_log::atomic_write_0600(path, lines.collect::<String>().as_bytes())?;
        let mut opts = OpenOptions::new();
        opts.append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(crate::app_log::OPEN_NOFOLLOW_NONBLOCK);
        }
        self.file = Some(opts.open(path)?);
        Ok(())
    }

    /// Makes sure a file exists, so that a missing one means it was lost.
    pub(super) fn ready(&mut self) -> bool {
        self.file.is_some() || self.rewrite().is_ok()
    }

    /// Notes that `exec_id` starts now, with this time limit.
    pub(super) fn claim(&mut self, machine: &str, exec_id: &str, limit: Duration) -> Claim {
        let hash = hash(machine, exec_id);
        if self.seen.contains_key(&hash) {
            return Claim::Repeat;
        }
        if self.seen.len() >= MAX_ENTRIES {
            self.file = None;
        }
        if !self.ready() || self.seen.len() >= MAX_ENTRIES {
            return Claim::Unsaved;
        }
        let until = now() + KEEP.max(limit * 2).as_secs();
        let written = self.file.as_mut().is_some_and(|file| {
            let line = format!("{hash} {until}\n");
            file.write_all(line.as_bytes()).is_ok() && file.sync_data().is_ok()
        });
        if !written {
            self.file = None;
            return Claim::Unsaved;
        }
        self.seen.insert(hash, until);
        Claim::New
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(1);

    #[test]
    fn a_started_command_is_remembered_after_a_restart_and_a_lost_file_is_noticed() {
        let dir = super::super::tests::Scratch::new();
        let path = dir.0.join("runs");
        let open = || Ledger::open(Some(path.clone()));
        let (mut ledger, lost) = open();
        assert!(lost, "no file yet");
        assert_eq!(ledger.claim("m", "run-1", LIMIT), Claim::New);
        assert_eq!(ledger.claim("m", "run-1", LIMIT), Claim::Repeat);
        assert_eq!(ledger.claim("other", "run-1", LIMIT), Claim::New);

        let (mut ledger, lost) = open();
        assert!(!lost);
        assert_eq!(ledger.claim("m", "run-1", LIMIT), Claim::Repeat);
        assert_eq!(ledger.claim("m", "run-2", LIMIT), Claim::New);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("run-"));

        std::fs::write(&path, format!("{saved}abc")).unwrap();
        assert!(!open().1, "a line cut short by a crash");
        std::fs::write(&path, format!("garbage\n{saved}")).unwrap();
        assert!(open().1);
        let (mut nowhere, _) = Ledger::open(None);
        assert_eq!(nowhere.claim("m", "run-9", LIMIT), Claim::Unsaved);
    }
}
