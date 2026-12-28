//! Reports changes inside a fixed set of local folders, without looking below them.
//!
//! Uses the system's own notifications (inotify, kqueue, change notifications), so an idle folder
//! costs nothing. Linux also reports a file edited in place; macOS and Windows report entries that
//! were added, removed, renamed, or replaced, and Windows edits as well.

use std::path::{Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "android"))]
#[path = "dir_watch/linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "dir_watch/macos.rs"]
mod imp;
#[cfg(windows)]
#[path = "dir_watch/windows.rs"]
mod imp;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    windows
)))]
mod imp {
    pub(super) struct Watch;
    impl Watch {
        pub(super) fn start(_: &[super::PathBuf], _: super::OnChange) -> Option<Self> {
            None
        }
    }
}

/// Most folders one [`DirWatch`] accepts.
pub const MAX_DIRS: usize = 48;

type OnChange = Box<dyn Fn(&Path) + Send>;

/// Watches until dropped.
pub struct DirWatch {
    _watch: imp::Watch,
}

impl DirWatch {
    /// Calls `on_change` from a background thread with the folder that changed. Returns `None`
    /// unless every folder can be watched, so the caller knows whether to rely on it.
    ///
    /// Opens each folder, so call it off the interface thread.
    #[must_use]
    pub fn start(dirs: &[PathBuf], on_change: impl Fn(&Path) + Send + 'static) -> Option<Self> {
        let usable = !dirs.is_empty() && dirs.len() <= MAX_DIRS;
        if !usable || !dirs.iter().all(|d| d.is_absolute()) {
            return None;
        }
        let watch = imp::Watch::start(dirs, Box::new(on_change))?;
        Some(Self { _watch: watch })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let dir = format!("wings-watch-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(dir);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("sub/deep")).expect("dirs");
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn next(rx: &Receiver<PathBuf>) -> Option<PathBuf> {
        let first = rx.recv_timeout(Duration::from_secs(10)).ok();
        // One action can be reported in several parts.
        while rx.recv_timeout(Duration::from_millis(150)).is_ok() {}
        first
    }

    #[test]
    fn reports_the_folder_that_changed_and_nothing_below_it() {
        let dir = Temp::new("report");
        let (root, sub) = (dir.0.clone(), dir.0.join("sub"));
        let (tx, rx) = channel();
        let dirs = [root.clone(), sub.clone()];
        // The thread that starts a watch does not stay, in the app either.
        let start = std::thread::spawn(move || {
            DirWatch::start(&dirs, move |p| {
                let _ = tx.send(p.to_path_buf());
            })
        });
        let watch = start.join().expect("started");
        assert!(watch.is_some());
        std::fs::write(root.join("a"), "1").expect("write");
        assert_eq!(next(&rx), Some(root.clone()));
        std::fs::write(sub.join("b"), "1").expect("write");
        assert_eq!(next(&rx), Some(sub.clone()));
        std::fs::rename(sub.join("b"), sub.join("c")).expect("rename");
        assert_eq!(next(&rx), Some(sub.clone()));
        std::fs::remove_file(sub.join("c")).expect("remove");
        assert_eq!(next(&rx), Some(sub.clone()));
        // Reading, and changes in folders that are not watched, are silent.
        let _ = std::fs::read_dir(&sub).expect("read").count();
        std::fs::write(sub.join("deep/x"), "1").expect("write");
        assert!(rx.recv_timeout(Duration::from_millis(400)).is_err());
        drop(watch);
        // The thread, and with it the sender, is gone once the watch is dropped.
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_err());
        assert_eq!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn a_watched_folder_can_still_be_renamed_and_deleted_and_so_can_its_parent() {
        let dir = Temp::new("rename");
        let (tx, rx) = channel();
        let (sub, deep) = (dir.0.join("sub"), dir.0.join("sub/deep"));
        let all = [deep.clone(), dir.0.clone(), sub.clone()];
        let _watch = DirWatch::start(&all, move |p| {
            let _ = tx.send(p.to_path_buf());
        });
        // Windows refuses this while something in the folder is open.
        std::fs::rename(&sub, dir.0.join("moved")).expect("rename the parent");
        std::fs::rename(dir.0.join("moved"), &sub).expect("rename it back");
        std::fs::rename(&deep, sub.join("né 日本")).expect("rename itself");
        std::fs::rename(sub.join("né 日本"), &deep).expect("rename back");
        std::fs::remove_dir(&deep).expect("delete");
        std::fs::rename(&sub, dir.0.join("other")).expect("rename it for good");
        while rx.recv_timeout(Duration::from_secs(10)).expect("told") != dir.0 {}
    }

    #[test]
    fn a_folder_that_cannot_be_watched_is_refused() {
        let dir = Temp::new("refuse");
        let start = |dirs: &[PathBuf]| DirWatch::start(dirs, |_| {}).is_some();
        assert!(!start(&[]));
        assert!(!start(&["relative".into()]));
        assert!(!start(&[dir.0.clone(), dir.0.join("missing")]));
        assert!(!start(&vec![dir.0.clone(); MAX_DIRS + 1]));
        std::fs::write(dir.0.join("file"), "").expect("write");
        assert!(!start(&[dir.0.join("file")]));
    }
}
