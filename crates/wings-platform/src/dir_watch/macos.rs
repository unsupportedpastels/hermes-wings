//! Folder notifications through kqueue.

use std::ffi::{c_int, c_void};
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

/// Opens a folder for notifications only, so it does not keep a volume from being ejected.
const O_EVTONLY: c_int = 0x8000;
const EVFILT_READ: i16 = -1;
const EVFILT_VNODE: i16 = -4;
const EV_ADD: u16 = 0x1;
const EV_CLEAR: u16 = 0x20;
/// Deleted, written to, extended, renamed.
const NOTES: u32 = 0x1 | 0x2 | 0x4 | 0x20;

#[repr(C)]
#[derive(Clone, Copy)]
struct Kevent {
    ident: usize,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
    udata: *mut c_void,
}

// SAFETY: Declarations match kqueue(2) on 64-bit macOS; the timeout is only ever null.
unsafe extern "C" {
    fn kqueue() -> c_int;
    fn kevent(
        kq: c_int,
        changes: *const Kevent,
        change_count: c_int,
        events: *mut Kevent,
        event_count: c_int,
        timeout: *const c_void,
    ) -> c_int;
}

fn watch_for(fd: RawFd, filter: i16, fflags: u32) -> Option<Kevent> {
    Some(Kevent {
        ident: usize::try_from(fd).ok()?,
        filter,
        flags: EV_ADD | EV_CLEAR,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    })
}

fn add(kq: &OwnedFd, event: Kevent) -> bool {
    // SAFETY: one live change entry is passed and no events are asked for.
    let done = unsafe {
        kevent(
            kq.as_raw_fd(),
            &event,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    done == 0
}

/// Closing this end wakes the thread, which then ends.
pub(super) struct Watch {
    _stop: UnixStream,
}

impl Watch {
    pub(super) fn start(dirs: &[PathBuf], on_change: super::OnChange) -> Option<Self> {
        // SAFETY: takes nothing; a negative result is an error and is not used.
        let fd = unsafe { kqueue() };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` was just opened here and nothing else owns it.
        let kq = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut watched: Vec<(File, PathBuf)> = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let mut options = OpenOptions::new();
            let file = options.read(true).custom_flags(O_EVTONLY).open(dir).ok()?;
            let is_dir = file.metadata().ok()?.is_dir();
            if !is_dir || !add(&kq, watch_for(file.as_raw_fd(), EVFILT_VNODE, NOTES)?) {
                return None;
            }
            watched.push((file, dir.clone()));
        }
        let (stop, stopped) = UnixStream::pair().ok()?;
        if !add(&kq, watch_for(stopped.as_raw_fd(), EVFILT_READ, 0)?) {
            return None;
        }
        let body = move || {
            loop {
                let mut event = Kevent {
                    ident: 0,
                    filter: 0,
                    flags: 0,
                    fflags: 0,
                    data: 0,
                    udata: std::ptr::null_mut(),
                };
                // SAFETY: `event` has room for the one event asked for; null waits forever.
                let got = unsafe {
                    kevent(
                        kq.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        &mut event,
                        1,
                        std::ptr::null(),
                    )
                };
                if got < 0 {
                    // Interrupted by a signal; anything else would repeat, so do not spin.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                let of = |fd: RawFd| usize::try_from(fd) == Ok(event.ident);
                if event.filter == EVFILT_READ && of(stopped.as_raw_fd()) {
                    return;
                }
                let hit = watched.iter().find(|(file, _)| of(file.as_raw_fd()));
                if let Some((_, dir)) = hit {
                    on_change(dir);
                }
            }
        };
        let thread = std::thread::Builder::new().name("wings-dir-watch".into());
        thread.spawn(body).ok()?;
        Some(Self { _stop: stop })
    }
}
