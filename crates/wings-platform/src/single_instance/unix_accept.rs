use super::{ACK, Handoff, MAX_HANDOFF_BYTES};
use std::{
    ffi::{c_int, c_short},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Total time the running instance gives one connection.
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(50);
/// Maximum handoff connections multiplexed concurrently inside `accept_loop`.
pub(super) const MAX_CONCURRENT_HANDOFFS: usize = 4;

const POLLIN: c_short = 0x0001;
const POLLOUT: c_short = 0x0004;
const POLLERR: c_short = 0x0008;
const POLLHUP: c_short = 0x0010;
const POLLNVAL: c_short = 0x0020;

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
))]
type Nfds = std::ffi::c_uint;

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
type Nfds = std::ffi::c_ulong;

#[repr(C)]
#[derive(Clone, Copy)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

impl PollFd {
    const fn new(fd: c_int, events: c_short) -> Self {
        Self {
            fd,
            events,
            revents: 0,
        }
    }
}

fn poll_fds(fds: &mut [PollFd], timeout_ms: c_int) -> c_int {
    // SAFETY: Declaration matches the standard POSIX `poll(2)` ABI.
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: Nfds, timeout: c_int) -> c_int;
    }
    let nfds = Nfds::try_from(fds.len()).unwrap_or(Nfds::MAX);
    // SAFETY: `fds` points to `nfds` valid, writable `PollFd` entries.
    unsafe { poll(fds.as_mut_ptr(), nfds, timeout_ms) }
}

struct AcceptInner {
    shutdown: bool,
    wake_tx: Option<UnixStream>,
    handle: Option<JoinHandle<()>>,
}

/// Lifecycle controller for the single non-blocking `accept_loop` thread.
///
/// The accept thread never acquires `inner`, so `request_stop` and `stop_and_join` cannot
/// deadlock with it.
pub(super) struct AcceptServer {
    shutdown: Arc<AtomicBool>,
    inner: Mutex<AcceptInner>,
}

impl AcceptServer {
    pub(super) fn new() -> Self {
        Self {
            shutdown: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(AcceptInner {
                shutdown: false,
                wake_tx: None,
                handle: None,
            }),
        }
    }

    /// Start the `accept_loop` thread unless shutdown was already requested or a thread is
    /// already attached. Returns `false` if the thread was not started.
    pub(super) fn start(&self, listener: UnixListener, tx: async_channel::Sender<Handoff>) -> bool {
        if listener.set_nonblocking(true).is_err() {
            return false;
        }
        let Ok((wake_rx, wake_tx)) = UnixStream::pair() else {
            return false;
        };
        if wake_rx.set_nonblocking(true).is_err() || wake_tx.set_nonblocking(true).is_err() {
            return false;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown || guard.handle.is_some() {
            return false;
        }
        let shutdown = Arc::clone(&self.shutdown);
        let Ok(handle) = std::thread::Builder::new()
            .name("wings-single-instance".into())
            .spawn(move || accept_loop(listener, wake_rx, shutdown, tx))
        else {
            return false;
        };
        guard.wake_tx = Some(wake_tx);
        guard.handle = Some(handle);
        true
    }

    /// Signal shutdown and wake `accept_loop` without blocking on `join`.
    pub(super) fn request_stop(&self) {
        self.shutdown.store(true, Ordering::Release);
        let wake_tx = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            guard.wake_tx.take()
        };
        signal_wake(wake_tx);
    }

    /// Signal shutdown, wake `accept_loop`, and join the thread unless called from it.
    pub(super) fn stop_and_join(&self) {
        self.shutdown.store(true, Ordering::Release);
        let (wake_tx, handle) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            (guard.wake_tx.take(), guard.handle.take())
        };
        signal_wake(wake_tx);
        if let Some(handle) = handle {
            join_if_other_thread(handle);
        }
    }
}

pub(super) fn join_if_other_thread(handle: JoinHandle<()>) {
    if handle.thread().id() != std::thread::current().id() {
        let _ = handle.join();
    }
}

fn signal_wake(wake_tx: Option<UnixStream>) {
    if let Some(mut wake) = wake_tx {
        let _ = wake.write_all(b"x");
    }
}

enum ConnState {
    Reading { buf: Vec<u8> },
    WritingAck { written: usize },
}

enum ConnStep {
    Keep,
    Drop,
    ChannelClosed,
}

struct ActiveConn {
    stream: UnixStream,
    deadline: Instant,
    state: ConnState,
}

impl ActiveConn {
    fn new(stream: UnixStream, now: Instant) -> Self {
        Self {
            stream,
            deadline: now + IO_TIMEOUT,
            state: ConnState::Reading { buf: Vec::new() },
        }
    }

    fn poll_events(&self) -> c_short {
        match self.state {
            ConnState::Reading { .. } => POLLIN,
            ConnState::WritingAck { .. } => POLLOUT,
        }
    }

    fn step(&mut self, revents: c_short, tx: &async_channel::Sender<Handoff>) -> ConnStep {
        if revents & POLLNVAL != 0 {
            return ConnStep::Drop;
        }
        if let ConnState::Reading { buf } = &mut self.state {
            if revents & (POLLIN | POLLHUP) == 0 {
                return if revents & POLLERR != 0 {
                    ConnStep::Drop
                } else {
                    ConnStep::Keep
                };
            }
            let mut tmp = [0u8; 8192];
            loop {
                match self.stream.read(&mut tmp) {
                    Ok(0) => {
                        let Some(handoff) = Handoff::parse(buf) else {
                            return ConnStep::Drop;
                        };
                        match tx.try_send(handoff) {
                            Ok(()) => {
                                self.state = ConnState::WritingAck { written: 0 };
                                break;
                            }
                            // Full: refuse with no ack, so the sender logs it undelivered.
                            Err(async_channel::TrySendError::Full(_)) => return ConnStep::Drop,
                            Err(async_channel::TrySendError::Closed(_)) => {
                                return ConnStep::ChannelClosed;
                            }
                        }
                    }
                    Ok(n) => {
                        if buf.len().saturating_add(n) > MAX_HANDOFF_BYTES {
                            return ConnStep::Drop;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        return if revents & POLLERR != 0 {
                            ConnStep::Drop
                        } else {
                            ConnStep::Keep
                        };
                    }
                    Err(_) => return ConnStep::Drop,
                }
            }
        }
        if let ConnState::WritingAck { written } = &mut self.state {
            if revents & (POLLERR | POLLHUP) != 0 && *written > 0 {
                return ConnStep::Drop;
            }
            while *written < ACK.len() {
                match self.stream.write(&ACK[*written..]) {
                    Ok(0) => return ConnStep::Drop,
                    Ok(n) => *written += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        return if revents & (POLLERR | POLLHUP) != 0 {
                            ConnStep::Drop
                        } else {
                            ConnStep::Keep
                        };
                    }
                    Err(_) => return ConnStep::Drop,
                }
            }
            return ConnStep::Drop;
        }
        ConnStep::Keep
    }
}

fn next_poll_timeout(
    now: Instant,
    active: &[ActiveConn],
    accept_resume_at: Option<Instant>,
) -> c_int {
    let mut earliest = accept_resume_at;
    for conn in active {
        earliest = Some(match earliest {
            Some(cur) => cur.min(conn.deadline),
            None => conn.deadline,
        });
    }
    let Some(deadline) = earliest else {
        return -1;
    };
    let Some(rem) = deadline.checked_duration_since(now) else {
        return 0;
    };
    let ms = rem.as_millis() + u128::from(rem.subsec_nanos() % 1_000_000 != 0);
    c_int::try_from(ms.max(1)).unwrap_or(c_int::MAX)
}

fn drain_wake(wake_rx: &mut UnixStream) -> bool {
    let mut buf = [0u8; 16];
    loop {
        match wake_rx.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

fn accept_loop(
    listener: UnixListener,
    mut wake_rx: UnixStream,
    shutdown: Arc<AtomicBool>,
    tx: async_channel::Sender<Handoff>,
) {
    let mut active: Vec<ActiveConn> = Vec::with_capacity(MAX_CONCURRENT_HANDOFFS);
    let mut accept_resume_at: Option<Instant> = None;

    while !shutdown.load(Ordering::Acquire) {
        let now = Instant::now();
        active.retain(|conn| conn.deadline > now);
        if accept_resume_at.is_some_and(|at| at <= now) {
            accept_resume_at = None;
        }

        let mut fds = [PollFd::new(-1, 0); 2 + MAX_CONCURRENT_HANDOFFS];
        fds[0] = PollFd::new(wake_rx.as_raw_fd(), POLLIN);
        let mut len = 1;
        let listener_slot = if accept_resume_at.is_none() && active.len() < MAX_CONCURRENT_HANDOFFS
        {
            let idx = len;
            fds[idx] = PollFd::new(listener.as_raw_fd(), POLLIN);
            len += 1;
            Some(idx)
        } else {
            None
        };
        let conn_start = len;
        for conn in &active {
            fds[len] = PollFd::new(conn.stream.as_raw_fd(), conn.poll_events());
            len += 1;
        }

        let timeout_ms = next_poll_timeout(now, &active, accept_resume_at);
        let rc = poll_fds(&mut fds[..len], timeout_ms);
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted || shutdown.load(Ordering::Acquire) {
                continue;
            }
            std::thread::sleep(ACCEPT_ERROR_PAUSE);
            continue;
        }
        if rc == 0 {
            continue;
        }

        let wake_revents = fds[0].revents;
        if wake_revents & (POLLHUP | POLLERR | POLLNVAL) != 0
            || (wake_revents & POLLIN != 0 && drain_wake(&mut wake_rx))
            || shutdown.load(Ordering::Acquire)
        {
            break;
        }

        let mut channel_closed = false;
        for idx in (0..active.len()).rev() {
            let revents = fds[conn_start + idx].revents;
            if revents == 0 {
                continue;
            }
            match active[idx].step(revents, &tx) {
                ConnStep::Keep => {}
                ConnStep::Drop => {
                    active.swap_remove(idx);
                }
                ConnStep::ChannelClosed => {
                    channel_closed = true;
                    break;
                }
            }
        }
        if channel_closed || shutdown.load(Ordering::Acquire) {
            break;
        }

        if let Some(slot) = listener_slot {
            let revents = fds[slot].revents;
            if revents & POLLNVAL != 0 {
                break;
            }
            if revents & (POLLIN | POLLERR | POLLHUP) != 0 {
                let accepted_at = Instant::now();
                let mut accepted_any = false;
                while active.len() < MAX_CONCURRENT_HANDOFFS && !shutdown.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted_any = true;
                            if stream.set_nonblocking(true).is_ok() {
                                active.push(ActiveConn::new(stream, accepted_at));
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            if !accepted_any && revents & (POLLERR | POLLHUP) != 0 {
                                accept_resume_at = Some(Instant::now() + ACCEPT_ERROR_PAUSE);
                            }
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            // A persistent error (out of descriptors) must not spin a core.
                            accept_resume_at = Some(Instant::now() + ACCEPT_ERROR_PAUSE);
                            break;
                        }
                    }
                }
            }
        }
    }
}
