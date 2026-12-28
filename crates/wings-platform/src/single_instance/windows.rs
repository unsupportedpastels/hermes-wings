//! Windows single-instance lock and named-pipe handoff matching the Unix contract.
//!
//! - Named mutex `Local\hermes-wings-instance-<hash>` (per-session namespace, no `Global\`)
//!   and inbound pipe `\\.\pipe\hermes-wings-handoff-<hash>` keyed by SHA-256 of the normalized
//!   canonical config folder plus the current user SID and session ID, so isolated folders,
//!   users (even sharing a session), and sessions stay separate.
//! - Pipe uses `PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED` and
//!   `PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS` (1 instance).
//!   Mutex and pipe both carry a protected `SECURITY_ATTRIBUTES` descriptor with explicit owner
//!   and DACL (`O:<current-user-sid>D:P(A;;GA;;;<current-user-sid>)`) via `advapi32` FFI and fail
//!   closed on error.
//! - Secondaries open the pipe with `FILE_WRITE_DATA | READ_CONTROL` and
//!   `SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS` (`security_qos_flags`) under bounded retry
//!   (`WaitNamedPipeW` on `ERROR_PIPE_BUSY`, sleep on `ERROR_FILE_NOT_FOUND`), verify both the
//!   pipe owner SID (`GetSecurityInfo` + `EqualSid`) and server session ID
//!   (`GetNamedPipeServerSessionId`) before writing, then send the exact EOF-delimited
//!   [`Handoff::encode`] JSON bytes and exit 0 (one-way inbound pipe: no 2-byte ack is read back).
//! - Primary runs overlapped accept/read with raw `*mut Overlapped`, null `lpNumberOfBytesRead`
//!   (querying `GetOverlappedResult`), `IO_TIMEOUT`, and [`MAX_HANDOFF_BYTES`]. Both
//!   `ERROR_PIPE_CONNECTED` and `ERROR_NO_DATA` from `ConnectNamedPipe` drain buffered bytes
//!   before `DisconnectNamedPipe`. `Drop` sets shutdown + manual-reset event, cancels/reaps
//!   pending overlapped I/O, joins the thread, closes the pipe, and releases/closes the mutex on
//!   the owning thread.
//! - Uses compact FIPS 180-4 SHA-256 and a `tokio::sync::mpsc` wrapper matching
//!   `async_channel::Receiver::recv(&self)` because `sha2`/`async-channel` remain `cfg(unix)`-gated.

use super::{HANDOFF_QUEUE, Handoff, MAX_HANDOFF_BYTES};
use std::{fmt::Write as _, io, path::Path};

pub use tokio::sync::mpsc::error::TrySendError;

/// `desktop.log` line for a second launch whose handoff failed, matching Unix verbatim.
pub const UNDELIVERED_LOG_LINE: &str = "[second-instance] handoff not delivered: another Hermes Wings holds this config folder but did not answer; exiting";
#[cfg(windows)]
const PEER_MISMATCH_LOG_LINE: &str =
    "[second-instance] handoff rejected: pipe peer owner/session check failed";
const MUTEX_PREFIX: &str = r"Local\hermes-wings-instance-";
const PIPE_PREFIX: &str = r"\\.\pipe\hermes-wings-handoff-";
const HASH_HEX_BYTES: usize = 16;

const ERR_NO_DATA: u32 = 232;
const ERR_PIPE_CONNECTED: u32 = 535;
const ERR_IO_PENDING: u32 = 997;

#[cfg(windows)]
#[path = "windows_ffi.rs"]
mod ffi;

/// Derived Windows kernel object names for one config folder (and optional user/session scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceNames {
    pub mutex: String,
    pub pipe: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectAction {
    Drain,
    Pending,
    Reset,
}

const fn classify_connect_error(err: u32) -> ConnectAction {
    match err {
        ERR_PIPE_CONNECTED | ERR_NO_DATA => ConnectAction::Drain,
        ERR_IO_PENDING => ConnectAction::Pending,
        _ => ConnectAction::Reset,
    }
}

fn bad_input(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn normalize_dir_key(dir: &Path) -> io::Result<Vec<u8>> {
    let raw = dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(bad_input("invalid config folder path"));
    }
    let s: Vec<u8> = raw
        .iter()
        .map(|&b| if b == b'/' { b'\\' } else { b })
        .collect();
    let (unc, rest) = match s.strip_prefix(br"\\?\") {
        Some(r) if r.len() >= 4 && r[..4].eq_ignore_ascii_case(br"unc\") => (true, &r[4..]),
        Some(r) => (false, r),
        None => s
            .strip_prefix(br"\\")
            .map_or((false, s.as_slice()), |r| (true, r)),
    };
    let parts: Vec<Vec<u8>> = rest
        .split(|&b| b == b'\\')
        .filter(|p| !p.is_empty() && *p != b".")
        .map(<[u8]>::to_ascii_lowercase)
        .collect();
    if parts.is_empty() {
        return Err(bad_input("empty config folder path"));
    }
    let mut out = if unc { br"\\".to_vec() } else { Vec::new() };
    out.extend_from_slice(&parts.join(&b'\\'));
    if !unc
        && matches!(
            parts.as_slice(),
            [p] if matches!(p.as_slice(), [c, b':'] if c.is_ascii_alphabetic())
        )
    {
        out.push(b'\\');
    }
    Ok(out)
}

fn format_hash(digest: &[u8; 32]) -> String {
    let mut hex = String::with_capacity(HASH_HEX_BYTES * 2);
    for &b in &digest[..HASH_HEX_BYTES] {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Pure derivation of the Windows mutex and named-pipe names for a normalized `dir_key` and
/// optional `user_scope` (typically `"{sid}:{session_id}"`).
///
/// When `user_scope` is non-empty, it is separated from `dir_key` by a NUL byte before hashing
/// both the `Local\` mutex and machine-global pipe names so distinct users and sessions sharing
/// a config path do not collide.
pub fn instance_names_for(dir_key: &[u8], user_scope: &str) -> io::Result<InstanceNames> {
    if dir_key.is_empty() || dir_key.contains(&0) {
        return Err(bad_input("invalid normalized config folder key"));
    }
    if user_scope.as_bytes().contains(&0) {
        return Err(bad_input("embedded NUL in user scope"));
    }
    let hex = if user_scope.is_empty() {
        format_hash(&sha256(dir_key))
    } else {
        let mut scoped_key = Vec::with_capacity(dir_key.len() + 1 + user_scope.len());
        scoped_key.extend_from_slice(dir_key);
        scoped_key.push(0);
        scoped_key.extend_from_slice(user_scope.as_bytes());
        format_hash(&sha256(&scoped_key))
    };
    Ok(InstanceNames {
        mutex: format!("{MUTEX_PREFIX}{hex}"),
        pipe: format!("{PIPE_PREFIX}{hex}"),
    })
}

/// Pure derivation of the Windows mutex and named-pipe names for `dir` without a user scope
/// (no filesystem I/O).
pub fn instance_names(dir: &Path) -> io::Result<InstanceNames> {
    instance_names_for(&normalize_dir_key(dir)?, "")
}

fn encode_wide_nul(value: &str) -> io::Result<Vec<u16>> {
    if value.contains('\0') {
        return Err(bad_input("embedded NUL in object name"));
    }
    Ok(value.encode_utf16().chain(std::iter::once(0)).collect())
}

fn is_valid_sid_string(sid: &str) -> bool {
    sid.len() >= 5
        && sid.starts_with("S-")
        && !sid.ends_with('-')
        && !sid.contains("--")
        && sid.bytes().skip(2).all(|b| b.is_ascii_digit() || b == b'-')
}

/// Build an owner-and-DACL-only SDDL string stamping `sid_string` explicitly as owner.
fn owner_only_sddl(sid_string: &str) -> String {
    format!("O:{sid_string}D:P(A;;GA;;;{sid_string})")
}

fn append_handoff_chunk(buf: &mut Vec<u8>, chunk: &[u8]) -> bool {
    if chunk.len() > MAX_HANDOFF_BYTES.saturating_sub(buf.len()) {
        return false;
    }
    buf.extend_from_slice(chunk);
    true
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h = [
        0x6a09_e667u32,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&(data.len() as u64).wrapping_mul(8).to_be_bytes());
    let mut w = [0u32; 64];
    for blk in msg.as_chunks::<64>().0 {
        for (i, c) in blk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut out = [0u8; 32];
    for (dst, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *dst = word.to_be_bytes();
    }
    out
}

/// Error returned by [`Receiver::recv`] once the sender drops and the queue drains.
#[derive(Debug, PartialEq, Eq)]
pub struct RecvError;

/// Bounded sender matching the non-blocking `try_send` contract of `async_channel::Sender`.
pub type Sender<T> = tokio::sync::mpsc::Sender<T>;

/// Bounded async receiver matching the `recv(&self)` contract of `async_channel::Receiver`.
pub struct Receiver<T>(tokio::sync::Mutex<tokio::sync::mpsc::Receiver<T>>);

impl<T> Receiver<T> {
    pub async fn recv(&self) -> Result<T, RecvError> {
        self.0.lock().await.recv().await.ok_or(RecvError)
    }
}

/// The bounded queue between the accept thread and the app.
pub fn handoff_channel() -> (Sender<Handoff>, Receiver<Handoff>) {
    let (tx, rx) = tokio::sync::mpsc::channel(HANDOFF_QUEUE);
    (tx, Receiver(tokio::sync::Mutex::new(rx)))
}

#[cfg(windows)]
mod win {
    use super::{ffi::*, *};
    use std::{
        fs::OpenOptions,
        io::Write,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr::null_mut,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::JoinHandle,
        time::Instant,
    };

    enum WaitResult {
        Done(u32),
        Eof,
        Failed,
    }

    struct PipeLoop {
        pipe: OwnedHandle,
        io_ev: OwnedHandle,
        stop: Arc<OwnedHandle>,
        shutdown: Arc<AtomicBool>,
        listening: Arc<AtomicBool>,
    }

    impl PipeLoop {
        fn overlapped_result(&self, ov: *mut Overlapped, wait: i32) -> WaitResult {
            let mut xfer = 0u32;
            let op = ov.cast_const();
            // SAFETY: `self.pipe.0` is valid and `op` points to the caller's live `Overlapped`.
            let ok = unsafe { GetOverlappedResult(self.pipe.0, op, &raw mut xfer, wait) };
            if ok != 0 {
                WaitResult::Done(xfer)
            } else if last_err() == ERR_BROKEN_PIPE {
                WaitResult::Eof
            } else {
                WaitResult::Failed
            }
        }

        fn wait(&self, ov: *mut Overlapped, ms: u32) -> WaitResult {
            let hs = [self.stop.0, self.io_ev.0];
            // SAFETY: Both event handles stay valid for `WaitForMultipleObjects`.
            let rc = unsafe { WaitForMultipleObjects(2, hs.as_ptr(), 0, ms) };
            if rc != WAIT_OBJECT_0 + 1 {
                let (p, op, mut ign) = (self.pipe.0, ov.cast_const(), 0u32);
                // SAFETY: `p` and `op` are valid; `GetOverlappedResult(..., 1)` reaps before return.
                let _ = unsafe { CancelIoEx(p, op) };
                // SAFETY: Wait completes before stack `ov` or its read buffer drops.
                let _ = unsafe { GetOverlappedResult(p, op, &raw mut ign, 1) };
                return WaitResult::Failed;
            }
            self.overlapped_result(ov, 0)
        }

        fn read_handoff(&self) -> Option<Handoff> {
            let deadline = Instant::now() + IO_TIMEOUT;
            let (mut bytes, mut scratch) = (Vec::new(), [0u8; 8192]);
            loop {
                if self.shutdown.load(Ordering::SeqCst) {
                    return None;
                }
                let rem = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())?;
                let ms = u32::try_from(rem.as_millis())
                    .unwrap_or(INFINITE - 1)
                    .clamp(1, INFINITE - 1);
                // SAFETY: `self.io_ev` is a valid manual-reset event handle.
                let _ = unsafe { ResetEvent(self.io_ev.0) };
                let mut ov = overlapped(self.io_ev.0);
                let ov_ptr = &raw mut ov;
                let (p, dst, len) = (
                    self.pipe.0,
                    scratch.as_mut_ptr().cast(),
                    scratch.len() as u32,
                );
                // SAFETY: `scratch` and `ov` outlive completion or `self.wait` reap; `ReadFile`
                // takes a null byte-count pointer when using overlapped I/O.
                let ok = unsafe { ReadFile(p, dst, len, core::ptr::null_mut(), ov_ptr) };
                let res = if ok != 0 {
                    self.overlapped_result(ov_ptr, 1)
                } else {
                    match last_err() {
                        ERR_BROKEN_PIPE => break,
                        ERR_IO_PENDING => self.wait(ov_ptr, ms),
                        _ => return None,
                    }
                };
                let n = match res {
                    WaitResult::Done(n) => n as usize,
                    WaitResult::Eof => break,
                    WaitResult::Failed => return None,
                };
                if n == 0 {
                    break;
                }
                if !append_handoff_chunk(&mut bytes, &scratch[..n]) {
                    return None;
                }
            }
            Handoff::parse(&bytes)
        }

        fn run(self, tx: Sender<Handoff>) {
            while !self.shutdown.load(Ordering::SeqCst) {
                // SAFETY: `self.io_ev` is a valid manual-reset event handle.
                let _ = unsafe { ResetEvent(self.io_ev.0) };
                let mut ov = overlapped(self.io_ev.0);
                let ov_ptr = &raw mut ov;
                // SAFETY: `self.pipe` is an overlapped server pipe; `ov` is reaped before leaving.
                let conn = unsafe { ConnectNamedPipe(self.pipe.0, ov_ptr) };
                if conn == 0 {
                    match classify_connect_error(last_err()) {
                        ConnectAction::Drain => {}
                        ConnectAction::Pending => match self.wait(ov_ptr, INFINITE) {
                            WaitResult::Done(_) => {}
                            _ if self.shutdown.load(Ordering::SeqCst) => break,
                            _ => {
                                std::thread::sleep(RETRY_PAUSE);
                                continue;
                            }
                        },
                        ConnectAction::Reset => {
                            // SAFETY: Valid server-side named pipe handle.
                            let _ = unsafe { DisconnectNamedPipe(self.pipe.0) };
                            std::thread::sleep(RETRY_PAUSE);
                            continue;
                        }
                    }
                }
                let closed = !self.shutdown.load(Ordering::SeqCst)
                    && self
                        .read_handoff()
                        .is_some_and(|h| matches!(tx.try_send(h), Err(TrySendError::Closed(_))));
                // SAFETY: Disconnects client instance so the pipe can accept the next connection.
                let _ = unsafe { DisconnectNamedPipe(self.pipe.0) };
                if closed {
                    break;
                }
            }
            self.listening.store(false, Ordering::SeqCst);
        }
    }

    fn create_pipe(names: &InstanceNames, sec: &OwnerSecurity) -> io::Result<OwnedHandle> {
        let wide = encode_wide_nul(&names.pipe)?;
        let (sa, ms, p) = (sec.attrs(), IO_TIMEOUT.as_millis() as u32, wide.as_ptr());
        let (om, pm, ib, sp) = (PIPE_OPEN_MODE, PIPE_MODE, PIPE_IN_BUFFER, &raw const sa);
        // SAFETY: `p` is NUL-terminated UTF-16 and `sa` references `sec`'s live SD.
        let raw = unsafe { CreateNamedPipeW(p, om, pm, 1, 0, ib, ms, sp) };
        OwnedHandle::check(raw, true)
    }

    fn verify_pipe_peer(raw_handle: Handle, sec: &OwnerSecurity) -> bool {
        let mut owner_sid = null_mut();
        let mut sd = null_mut();
        // SAFETY: `raw_handle` is a live pipe handle opened with `READ_CONTROL`; `owner_sid` and
        // `sd` are writable out-pointers and unused outputs are null.
        let status = unsafe {
            GetSecurityInfo(
                raw_handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &raw mut owner_sid,
                null_mut(),
                null_mut(),
                null_mut(),
                &raw mut sd,
            )
        };
        if status != ERROR_SUCCESS {
            return false;
        }
        let Ok(_sd_mem) = LocalMem::non_null(sd) else {
            return false;
        };
        if owner_sid.is_null() {
            return false;
        }
        let cur_sid = sec.sid_ptr();
        // SAFETY: `owner_sid` points inside live `_sd_mem`; `cur_sid` points inside `sec`'s token.
        let same_owner = unsafe { EqualSid(owner_sid.cast_const(), cur_sid) };
        if same_owner == 0 {
            return false;
        }
        let mut server_session = 0u32;
        let ssp = &raw mut server_session;
        // SAFETY: `raw_handle` is a live client pipe handle; `ssp` is writable.
        let got_session = unsafe { GetNamedPipeServerSessionId(raw_handle, ssp) };
        got_session != 0 && server_session == sec.session_id()
    }

    fn send_handoff(
        dir: &Path,
        names: &InstanceNames,
        sec: &OwnerSecurity,
        handoff: &Handoff,
    ) -> io::Result<bool> {
        let (wide, payload) = (encode_wide_nul(&names.pipe)?, handoff.encode());
        let deadline = Instant::now() + SEND_TIMEOUT;
        let mut last = io::Error::new(io::ErrorKind::NotFound, "no instance pipe");
        for attempt in 0..CONNECT_ATTEMPTS {
            if attempt > 0 && Instant::now() >= deadline {
                break;
            }
            // `security_qos_flags` populates `dwSecurityQosFlags` (`CreateFile2`) and merges into
            // `dwFlagsAndAttributes` (`CreateFileW`), keeping impersonation anonymous.
            match OpenOptions::new()
                .access_mode(FILE_WRITE_DATA | READ_CONTROL)
                .security_qos_flags(CLIENT_SQOS)
                .open(&names.pipe)
            {
                Ok(mut pipe) => {
                    if !verify_pipe_peer(pipe.as_raw_handle(), sec) {
                        let _ = crate::app_log::append_line_in(dir, PEER_MISMATCH_LOG_LINE);
                        return Ok(false);
                    }
                    pipe.write_all(&payload)?;
                    return Ok(true);
                }
                Err(err) => {
                    let code = err.raw_os_error().map(|c| c as u32);
                    last = err;
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if code == Some(ERR_PIPE_BUSY) {
                        let ms = (rem.as_millis().min(200) as u32).max(1);
                        // SAFETY: `wide` is NUL-terminated UTF-16 for `WaitNamedPipeW`.
                        let _ = unsafe { WaitNamedPipeW(wide.as_ptr(), ms) };
                    } else if code == Some(ERR_FILE_NOT_FOUND) {
                        std::thread::sleep(RETRY_PAUSE.min(rem));
                    } else {
                        return Err(last);
                    }
                }
            }
        }
        Err(last)
    }

    fn try_take_mutex(handle: &OwnedHandle) -> bool {
        // SAFETY: `handle` is a valid Win32 mutex handle; timeout 0 polls without blocking.
        let rc = unsafe { WaitForSingleObject(handle.0, 0) };
        rc == WAIT_OBJECT_0 || rc == WAIT_ABANDONED
    }

    /// The outcome of claiming the config folder.
    pub enum Launch {
        Primary(Primary),
        /// Another process holds the mutex; `delivered` is `true` when the pipe write succeeded.
        Secondary {
            delivered: bool,
        },
    }

    /// Lock holder. Dropping stops/joins the accept thread, closes the pipe, and releases the mutex.
    pub struct Primary {
        pipe: Option<OwnedHandle>,
        _mutex: MutexHandle,
        listening: Arc<AtomicBool>,
        shutdown: Arc<AtomicBool>,
        stop_event: Option<Arc<OwnedHandle>>,
        worker: Option<JoinHandle<()>>,
    }

    impl Primary {
        /// Spawn the named-pipe accept thread and forward parsed handoffs to `tx`.
        pub fn serve(mut self, tx: Sender<Handoff>) -> Self {
            let Some(pipe) = self.pipe.take() else {
                return self;
            };
            let (stop, io_ev) = match (manual_event(), manual_event()) {
                (Ok(s), Ok(i)) => (Arc::new(s), i),
                (Err(e), _) | (_, Err(e)) => {
                    self.listening.store(false, Ordering::SeqCst);
                    eprintln!("[hermes] single-instance event unavailable: {e}");
                    return self;
                }
            };
            let ctx = PipeLoop {
                pipe,
                io_ev,
                stop: Arc::clone(&stop),
                shutdown: Arc::clone(&self.shutdown),
                listening: Arc::clone(&self.listening),
            };
            match std::thread::Builder::new()
                .name("wings-single-instance".into())
                .spawn(move || ctx.run(tx))
            {
                Ok(h) => {
                    self.stop_event = Some(stop);
                    self.worker = Some(h);
                }
                Err(e) => {
                    self.listening.store(false, Ordering::SeqCst);
                    eprintln!("[hermes] single-instance accept thread failed: {e}");
                }
            }
            self
        }

        /// Returns `true` while the handoff named pipe is created and actively listening.
        pub fn listening(&self) -> bool {
            self.listening.load(Ordering::SeqCst)
        }
    }

    impl Drop for Primary {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            self.listening.store(false, Ordering::SeqCst);
            if let Some(ev) = &self.stop_event {
                // SAFETY: `ev` is a live manual-reset Win32 event handle.
                let _ = unsafe { SetEvent(ev.0) };
            }
            if let Some(w) = self.worker.take() {
                let _ = w.join();
            }
        }
    }

    /// Start serving handoffs on a bounded channel and return the lock guard plus receiver.
    pub fn listen(primary: Primary) -> (Primary, Receiver<Handoff>) {
        let (tx, rx) = handoff_channel();
        (primary.serve(tx), rx)
    }

    /// Claim `dir` for this process, or hand `handoff` to the process that holds it.
    pub fn acquire(dir: &Path, handoff: &Handoff) -> io::Result<Launch> {
        std::fs::create_dir_all(dir)?;
        let dir_key = normalize_dir_key(&std::fs::canonicalize(dir)?)?;
        let sec = OwnerSecurity::current_user()?;
        let names = instance_names_for(&dir_key, &sec.user_scope())?;
        let (sa, wide) = (sec.attrs(), encode_wide_nul(&names.mutex)?);
        // SAFETY: `wide` is NUL-terminated UTF-16 and `sa` references `sec`'s live SD.
        let raw = unsafe { CreateMutexW(&raw const sa, 1, wide.as_ptr()) };
        let create_err = last_err();
        let handle = OwnedHandle::check(raw, false)?;
        if create_err == ERR_ALREADY_EXISTS {
            if MutexHandle::is_held_here(&names.mutex) {
                let delivered = send_handoff(dir, &names, &sec, handoff).unwrap_or(false);
                return Ok(Launch::Secondary { delivered });
            }
            if !try_take_mutex(&handle) {
                let delivered = send_handoff(dir, &names, &sec, handoff).unwrap_or(false);
                if delivered || !try_take_mutex(&handle) {
                    return Ok(Launch::Secondary { delivered });
                }
            }
        }
        let pipe = create_pipe(&names, &sec)
            .inspect_err(|e| eprintln!("[hermes] single-instance pipe unavailable: {e}"))
            .ok();
        Ok(Launch::Primary(Primary {
            listening: Arc::new(AtomicBool::new(pipe.is_some())),
            pipe,
            _mutex: MutexHandle::new(handle, names.mutex),
            shutdown: Arc::new(AtomicBool::new(false)),
            stop_event: None,
            worker: None,
        }))
    }

    /// Startup gate used by `main`: returns the lock holder, or exits 0 after a handoff.
    pub fn startup(dir: &Path, handoff: &Handoff) -> Option<Primary> {
        match acquire(dir, handoff) {
            Ok(Launch::Primary(p)) => Some(p),
            Ok(Launch::Secondary { delivered }) => {
                eprintln!(
                    "[hermes] Hermes Wings is already running (handoff delivered={delivered})"
                );
                if !delivered {
                    let _ = crate::app_log::append_line_in(dir, UNDELIVERED_LOG_LINE);
                }
                std::process::exit(0)
            }
            Err(e) => {
                eprintln!("[hermes] single-instance lock unavailable: {e}");
                None
            }
        }
    }
}

#[cfg(windows)]
pub use win::{Launch, Primary, acquire, listen, startup};

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
