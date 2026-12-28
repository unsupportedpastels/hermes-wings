//! Folder notifications through inotify.

use std::ffi::{CString, c_char, c_int, c_ulong};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

const IN_CLOEXEC: c_int = 0o2_000_000;
const IN_NONBLOCK: c_int = 0o4_000;
const IN_CLOSE_WRITE: u32 = 0x8;
const IN_MOVED: u32 = 0x40 | 0x80;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_SELF_GONE: u32 = 0x400 | 0x800;
const IN_Q_OVERFLOW: u32 = 0x4000;
const IN_IGNORED: u32 = 0x8000;
const IN_ONLYDIR: u32 = 0x0100_0000;
const WANTED: u32 = IN_CLOSE_WRITE | IN_MOVED | IN_CREATE | IN_DELETE | IN_SELF_GONE | IN_ONLYDIR;
const POLLIN: i16 = 1;
/// Size of an event before its file name.
const HEADER: usize = 16;

#[repr(C)]
struct PollFd {
    fd: RawFd,
    events: i16,
    revents: i16,
}

// SAFETY: Declarations match the C library's inotify(7) and poll(2) prototypes.
unsafe extern "C" {
    fn inotify_init1(flags: c_int) -> c_int;
    fn inotify_add_watch(fd: c_int, path: *const c_char, mask: u32) -> c_int;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
}

/// Closing this end wakes the thread, which then ends.
pub(super) struct Watch {
    _stop: UnixStream,
}

impl Watch {
    pub(super) fn start(dirs: &[PathBuf], on_change: super::OnChange) -> Option<Self> {
        // SAFETY: takes flags only; a negative result is an error and is not used.
        let fd = unsafe { inotify_init1(IN_CLOEXEC | IN_NONBLOCK) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` was just opened here and nothing else owns it.
        let mut events = unsafe { File::from_raw_fd(fd) };
        let mut watched = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
            // SAFETY: `path` is NUL-terminated and lives through the call.
            let wd = unsafe { inotify_add_watch(events.as_raw_fd(), path.as_ptr(), WANTED) };
            if wd < 0 {
                return None;
            }
            watched.push((wd, dir.clone()));
        }
        let (stop, stopped) = UnixStream::pair().ok()?;
        let body = move || {
            let mut buf = [0; 16 * 1024];
            loop {
                let wait = |fd| PollFd {
                    fd,
                    events: POLLIN,
                    revents: 0,
                };
                let mut fds = [wait(events.as_raw_fd()), wait(stopped.as_raw_fd())];
                // SAFETY: `fds` is a live array of two entries and the length matches.
                let ready = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
                if fds[1].revents != 0 {
                    return;
                }
                if ready < 0 {
                    // Interrupted by a signal; anything else would repeat, so do not spin.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                let read = events.read(&mut buf).unwrap_or(0);
                let mut hit = vec![false; watched.len()];
                let mut at = 0;
                while at + HEADER <= read {
                    let word = |i: usize| {
                        let bytes = &buf[at + i..at + i + 4];
                        u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                    };
                    let (wd, mask) = (word(0).cast_signed(), word(4));
                    for (i, (own, _)) in watched.iter().enumerate() {
                        hit[i] |= mask & IN_Q_OVERFLOW != 0 || (*own == wd && mask != IN_IGNORED);
                    }
                    at += HEADER + word(12) as usize;
                }
                for ((_, dir), _) in watched.iter().zip(hit).filter(|(_, hit)| *hit) {
                    on_change(dir);
                }
            }
        };
        let thread = std::thread::Builder::new().name("wings-dir-watch".into());
        thread.spawn(body).ok()?;
        Some(Self { _stop: stop })
    }
}
