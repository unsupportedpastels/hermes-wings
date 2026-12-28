//! The folder with the user's unsent messages, one file each. It is Hermes Desktop's
//! `store/composer-outbox.ts`, `composer-draft-retry.ts` and `pending-submissions.ts` in one.
//!
//! Each running app writes in a folder of its own and holds a lock there. An app that starts takes
//! over the files of folders whose lock is free, so what another one has open is left alone and
//! nothing is taken twice.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use wings_protocol::core::unsent::SavedMessage;

use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, open_regular_readonly,
};

const LOCK: &str = "lock";
/// Larger than any message the composer takes.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// More than this is a sign of a fault; the rest stays on disk.
const MAX_FILES: usize = 1000;

/// Work on disk that has to happen in the order it was asked for: a text is saved in its new
/// place before it leaves the old one.
#[derive(Clone, Default)]
pub(crate) struct InOrder(Arc<Jobs>);

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Queue {
    items: VecDeque<Job>,
    scheduled: bool,
}

#[derive(Default)]
struct Jobs {
    waiting: Mutex<Queue>,
    running: Mutex<()>,
}

struct ClearOnPanic<'a>(&'a Mutex<Queue>);

impl Drop for ClearOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let waiting = self.0.lock();
            waiting.unwrap_or_else(PoisonError::into_inner).scheduled = false;
        }
    }
}

impl InOrder {
    /// Queues `job` and returns `true` when the caller should spawn a runner task.
    pub(crate) fn push(&self, job: impl FnOnce() + Send + 'static) -> bool {
        let waiting = self.0.waiting.lock();
        let mut waiting = waiting.unwrap_or_else(PoisonError::into_inner);
        waiting.items.push_back(Box::new(job));
        let spawn = !waiting.scheduled;
        waiting.scheduled = true;
        spawn
    }

    fn next(&self) -> Option<Job> {
        let waiting = self.0.waiting.lock();
        let mut waiting = waiting.unwrap_or_else(PoisonError::into_inner);
        let job = waiting.items.pop_front();
        if job.is_none() {
            waiting.scheduled = false;
        }
        job
    }

    /// Does everything asked for so far.
    pub(crate) fn run(&self) {
        let running = self.0.running.lock();
        let _running = running.unwrap_or_else(PoisonError::into_inner);
        let _guard = ClearOnPanic(&self.0.waiting);
        while let Some(job) = self.next() {
            job();
        }
    }
}

pub(crate) struct Journal {
    dir: PathBuf,
    /// Free again when this app ends, however it ends.
    _lock: File,
}

fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn is_message(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries.map(|e| e.path()).collect();
    files.sort();
    files
}

fn read(path: &Path) -> Option<SavedMessage> {
    let (file, _) = open_regular_readonly(path).ok()?;
    let mut text = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut text).ok()?;
    serde_json::from_slice(&text).ok()
}

impl Journal {
    /// Opens `root` and returns the messages that apps which are gone left there.
    pub(crate) fn open(root: &Path) -> io::Result<(Self, Vec<SavedMessage>)> {
        let private = |dir: &Path| ensure_private_dir(dir).map_err(io::Error::other);
        private(root)?;
        // One start at a time. The lock is held for a few renames only.
        let starting = open_lock(&root.join(LOCK))?;
        starting.lock()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |t| t.as_nanos());
        let dir = root.join(format!("{now}-{}", std::process::id()));
        private(&dir)?;
        let lock = open_lock(&dir.join(LOCK))?;
        lock.lock()?;
        let journal = Self { dir, _lock: lock };
        for other in files_in(root) {
            let real = fs::symlink_metadata(&other).is_ok_and(|m| m.is_dir());
            if real && other != journal.dir {
                journal.take_over(&other);
            }
        }
        drop(starting);
        let left = journal.read_all(root);
        Ok((journal, left))
    }

    fn take_over(&self, other: &Path) {
        let Ok(lock) = open_lock(&other.join(LOCK)) else {
            return;
        };
        if lock.try_lock().is_err() {
            return;
        }
        for file in files_in(other).into_iter().filter(|f| is_message(f)) {
            if let Some(name) = file.file_name() {
                _ = fs::rename(&file, self.dir.join(name));
            }
        }
        _ = fs::remove_file(other.join(LOCK));
        // Fails when something could not be moved, which the next start then tries again.
        _ = fs::remove_dir(other);
    }

    fn read_all(&self, root: &Path) -> Vec<SavedMessage> {
        let files = files_in(&self.dir).into_iter().filter(|f| is_message(f));
        let mut out = Vec::new();
        for file in files.take(MAX_FILES) {
            if let Some(message) = read(&file) {
                out.push(message);
            } else if let Some(name) = file.file_name() {
                let aside = root.join(name);
                if fs::rename(&file, &aside).is_ok() {
                    crate::damaged_files::keep_aside(&aside, 0);
                }
            }
        }
        out
    }

    fn path(&self, message: &SavedMessage) -> PathBuf {
        self.dir.join(format!("{}.json", message.file_name()))
    }

    pub(crate) fn write(&self, message: &SavedMessage) -> io::Result<()> {
        let text = serde_json::to_vec(message)?;
        atomic_write_0600(&self.path(message), &text)
    }

    pub(crate) fn remove(&self, message: &SavedMessage) -> io::Result<()> {
        match fs::remove_file(self.path(message)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[path = "unsent_disk_tests.rs"]
pub(crate) mod tests;
