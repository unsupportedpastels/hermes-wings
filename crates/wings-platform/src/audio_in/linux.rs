//! Linux microphone capture via `pw-record`, `parec`, or `arecord` (zero `unsafe`).
//!
//! Resolves the first executable binary strictly from absolute `PATH` directories (probing
//! `pw-record --help` for `--raw` support before selecting it so PipeWire < 1.4 falls back to
//! `parec` or `arecord`), streams raw 16 kHz mono signed 16-bit little-endian PCM from piped
//! stdout capped at [`MAX_SAMPLES`], and terminates and reaps the child process on `stop`,
//! `cancel`, `Drop`, or buffer exhaustion.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use super::{
    AudioInError, MAX_SAMPLES, StreamFrameSink, VOICE_CHANNELS, VOICE_SAMPLE_RATE_HZ,
    real_audio_in_denied,
};

const READ_BUF_BYTES: usize = 4096;
const PROBE_MAX_BYTES: usize = 64 * 1024;
#[cfg(not(test))]
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const SIGTERM_GRACE: Duration = Duration::from_millis(200);
const POLL_STEP: Duration = Duration::from_millis(5);
const READER_JOIN_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureTool {
    PwRecord,
    Parec,
    Arecord,
}

const RECORDERS: [(&str, CaptureTool); 3] = [
    ("pw-record", CaptureTool::PwRecord),
    ("parec", CaptureTool::Parec),
    ("arecord", CaptureTool::Arecord),
];

type ProbeCacheEntry = (PathBuf, u64, Option<SystemTime>, bool);

fn is_safe_binary_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.is_absolute() && !bytes.is_empty() && !bytes.starts_with(b"-") && !bytes.contains(&b'\0')
}

fn is_executable_file(candidate: &Path) -> bool {
    candidate
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn find_executable_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
}

/// Returns `true` when `pw-record --help` output advertises a standalone `--raw` option.
fn help_supports_raw(help_output: &[u8]) -> bool {
    help_output
        .split(|&b| b.is_ascii_whitespace() || matches!(b, b',' | b'=' | b'|' | b'[' | b']'))
        .any(|token| token == b"--raw")
}

/// Runs `bin --help` with isolated stdio, capped output, and a bounded timeout to detect `--raw`.
///
/// Returns `None` on invalid paths, spawn/thread failures, or timeouts so callers avoid caching
/// transient probe failures.
fn probe_help_supports_raw(bin: &Path, timeout: Duration) -> Option<bool> {
    if !is_safe_binary_path(bin) {
        return None;
    }
    let deadline = Instant::now() + timeout;
    let mut proc = loop {
        match Command::new(bin)
            .arg("--help")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => break child,
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy => {
                let wait = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|w| !w.is_zero())?;
                std::thread::sleep(wait.min(POLL_STEP));
            }
            Err(_) => return None,
        }
    };
    let Some(stdout) = proc.stdout.take() else {
        let _ = proc.kill();
        let _ = proc.wait();
        return None;
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let Ok(reader) = std::thread::Builder::new()
        .name("wings-audio-probe".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.take(PROBE_MAX_BYTES as u64).read_to_end(&mut buf);
            let _ = tx.send(buf);
        })
    else {
        let _ = proc.kill();
        let _ = proc.wait();
        return None;
    };

    let output = match deadline.checked_duration_since(Instant::now()) {
        Some(wait) => rx.recv_timeout(wait).ok(),
        None => rx.try_recv().ok(),
    };
    let Some(bytes) = output else {
        let _ = proc.kill();
        let _ = proc.wait();
        if !matches!(
            rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Timeout)
        ) {
            let _ = reader.join();
        }
        return None;
    };
    let _ = reader.join();

    let status = loop {
        match proc.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => return None,
        }
        let Some(wait) = deadline.checked_duration_since(Instant::now()) else {
            let _ = proc.kill();
            let _ = proc.wait();
            return None;
        };
        std::thread::sleep(wait.min(POLL_STEP));
    };
    Some(status.success() && help_supports_raw(&bytes))
}

fn cached_pw_record_supports_raw_in(
    cache: &Mutex<Option<ProbeCacheEntry>>,
    bin: &Path,
    probe: impl FnOnce(&Path) -> Option<bool>,
) -> bool {
    let stamp = bin
        .metadata()
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()));
    if let Some((len, modified)) = stamp {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_path, cached_len, cached_mod, supported)) = guard.as_ref()
            && cached_path == bin
            && *cached_len == len
            && *cached_mod == modified
        {
            return *supported;
        }
    }
    let result = probe(bin);
    if let (Some((len, modified)), Some(supported)) = (stamp, result) {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((bin.to_path_buf(), len, modified, supported));
    }
    result.unwrap_or(false)
}

#[cfg(not(test))]
fn cached_pw_record_supports_raw(bin: &Path) -> bool {
    if real_audio_in_denied() {
        return false;
    }
    static CACHE: OnceLock<Mutex<Option<ProbeCacheEntry>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    cached_pw_record_supports_raw_in(cache, bin, |path| {
        probe_help_supports_raw(path, PROBE_TIMEOUT)
    })
}

/// Resolves the highest-priority executable capture helper strictly from absolute `PATH` entries,
/// skipping `pw-record` when `supports_pw_raw` reports that `--raw` is unsupported.
fn select_recorder_in(
    path: &OsStr,
    mut supports_pw_raw: impl FnMut(&Path) -> bool,
) -> Option<(CaptureTool, PathBuf)> {
    for &(name, tool) in &RECORDERS {
        let Some(candidate) = find_executable_in(path, name) else {
            continue;
        };
        if tool == CaptureTool::PwRecord && !supports_pw_raw(&candidate) {
            continue;
        }
        return Some((tool, candidate));
    }
    None
}

/// Builds raw s16le stdout capture arguments for `tool`.
fn build_args(tool: CaptureTool, sample_rate: u32, channels: u16) -> Vec<String> {
    match tool {
        // `--raw` keeps PipeWire 1.4+ writing raw PCM to `-` instead of an AU container.
        CaptureTool::PwRecord => vec![
            "--raw".to_owned(),
            "--format=s16".to_owned(),
            format!("--rate={sample_rate}"),
            format!("--channels={channels}"),
            "-".to_owned(),
        ],
        CaptureTool::Parec => vec![
            "--raw".to_owned(),
            "--format=s16le".to_owned(),
            format!("--rate={sample_rate}"),
            format!("--channels={channels}"),
        ],
        CaptureTool::Arecord => vec![
            "-q".to_owned(),
            "-t".to_owned(),
            "raw".to_owned(),
            "-f".to_owned(),
            "S16_LE".to_owned(),
            "-r".to_owned(),
            sample_rate.to_string(),
            "-c".to_owned(),
            channels.to_string(),
        ],
    }
}

/// Builds a [`Command`] for an already-resolved absolute capture binary with isolated stdio.
fn build_command(
    tool: CaptureTool,
    bin: &Path,
    sample_rate: u32,
    channels: u16,
) -> Option<Command> {
    if !is_safe_binary_path(bin) {
        return None;
    }
    let mut cmd = Command::new(bin);
    cmd.args(build_args(tool, sample_rate, channels))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Some(cmd)
}

fn resolve_command_with(
    path: &OsStr,
    supports_pw_raw: impl FnMut(&Path) -> bool,
) -> Result<Command, AudioInError> {
    let (tool, bin) = select_recorder_in(path, supports_pw_raw).ok_or(AudioInError::Unavailable)?;
    build_command(tool, &bin, VOICE_SAMPLE_RATE_HZ, VOICE_CHANNELS).ok_or(AudioInError::Unavailable)
}

#[path = "linux_live.rs"]
pub(super) mod live;

/// Decodes little-endian `i16` PCM bytes into `out`, preserving an odd trailing byte in `carry`
/// across chunk boundaries and stopping once `out.len()` reaches `max_samples`.
///
/// Returns `true` when `out` has reached `max_samples`.
fn decode_s16le_chunk(
    bytes: &[u8],
    carry: &mut Option<u8>,
    out: &mut Vec<i16>,
    max_samples: usize,
) -> bool {
    if out.len() >= max_samples {
        *carry = None;
        return true;
    }
    let mut rest = bytes;
    if let Some(lo) = carry.take() {
        let Some((&hi, tail)) = rest.split_first() else {
            *carry = Some(lo);
            return false;
        };
        out.push(i16::from_le_bytes([lo, hi]));
        rest = tail;
        if out.len() >= max_samples {
            return true;
        }
    }
    let pairs = (rest.len() / 2).min(max_samples - out.len());
    out.extend(
        rest[..pairs * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes),
    );
    if out.len() >= max_samples {
        *carry = None;
        return true;
    }
    if rest.len() % 2 == 1 {
        *carry = rest.last().copied();
    }
    false
}

fn record_early_exit(early_exit: &Mutex<Option<ExitStatus>>, status: ExitStatus) {
    let mut slot = early_exit.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(status);
    }
}

fn record_post_signal_exit(early_exit: &Mutex<Option<ExitStatus>>, status: ExitStatus) {
    // Preserve genuine exit codes when the child exited between `try_wait` and signaling, while
    // ignoring signal deaths (`code().is_none()`) caused by our own termination signal.
    if status.code().is_some() {
        record_early_exit(early_exit, status);
    }
}

fn reap_if_exited(child: &Mutex<Option<Child>>, early_exit: &Mutex<Option<ExitStatus>>) {
    let exited = {
        let mut slot = child.lock().unwrap_or_else(|e| e.into_inner());
        match slot
            .as_mut()
            .and_then(|proc| proc.try_wait().ok().flatten())
        {
            Some(status) => {
                slot.take();
                Some(status)
            }
            None => None,
        }
    };
    if let Some(status) = exited {
        record_early_exit(early_exit, status);
    }
}

pub(super) fn find_kill_binary(path: Option<&OsStr>) -> Option<PathBuf> {
    for fixed in ["/bin/kill", "/usr/bin/kill"] {
        let candidate = Path::new(fixed);
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    path.and_then(|p| find_executable_in(p, "kill"))
}

fn send_sigterm(pid: u32, kill_bin: &Path) -> bool {
    if pid == 0 || i32::try_from(pid).is_err() || !is_safe_binary_path(kill_bin) {
        return false;
    }
    Command::new(kill_bin)
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn terminate_and_reap_with(
    child: &Mutex<Option<Child>>,
    early_exit: &Mutex<Option<ExitStatus>>,
    graceful: bool,
    kill_bin: Option<&Path>,
    grace: Duration,
    before_signal: impl FnOnce(),
) {
    let Some(mut proc) = child.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    if let Ok(Some(status)) = proc.try_wait() {
        record_early_exit(early_exit, status);
        return;
    }
    before_signal();
    if graceful
        && let Some(bin) = kill_bin
        && send_sigterm(proc.id(), bin)
    {
        let deadline = Instant::now() + grace;
        loop {
            if let Ok(Some(status)) = proc.try_wait() {
                record_post_signal_exit(early_exit, status);
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            std::thread::sleep(remaining.min(POLL_STEP));
        }
    }
    let _ = proc.kill();
    if let Ok(status) = proc.wait() {
        record_post_signal_exit(early_exit, status);
    }
}

fn terminate_and_reap(
    child: &Mutex<Option<Child>>,
    early_exit: &Mutex<Option<ExitStatus>>,
    graceful: bool,
) {
    let kill_bin = if graceful {
        let path = std::env::var_os("PATH");
        find_kill_binary(path.as_deref())
    } else {
        None
    };
    terminate_and_reap_with(
        child,
        early_exit,
        graceful,
        kill_bin.as_deref(),
        SIGTERM_GRACE,
        || {},
    );
}

fn map_spawn_error(err: &io::Error) -> AudioInError {
    match err.kind() {
        io::ErrorKind::PermissionDenied => AudioInError::Denied,
        io::ErrorKind::NotFound => AudioInError::Unavailable,
        _ => err
            .raw_os_error()
            .map_or(AudioInError::Unavailable, AudioInError::Backend),
    }
}

fn spawn_recorder(mut cmd: Command, max_samples: usize) -> Result<Recorder, AudioInError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut proc = cmd.spawn().map_err(|err| map_spawn_error(&err))?;
    let Some(mut stdout) = proc.stdout.take() else {
        let _ = proc.kill();
        let _ = proc.wait();
        return Err(AudioInError::Unavailable);
    };
    let child = Arc::new(Mutex::new(Some(proc)));
    let early_exit = Arc::new(Mutex::new(None));
    let samples = Arc::new(Mutex::new(Vec::with_capacity(
        max_samples.min(VOICE_SAMPLE_RATE_HZ as usize * 4),
    )));
    let discard = Arc::new(AtomicBool::new(false));
    let capped = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel(1);

    let r_child = Arc::clone(&child);
    let r_exit = Arc::clone(&early_exit);
    let r_samples = Arc::clone(&samples);
    let r_discard = Arc::clone(&discard);
    let r_capped = Arc::clone(&capped);
    let reader = std::thread::Builder::new()
        .name("wings-audio-in".to_owned())
        .spawn(move || {
            let mut carry = None;
            let mut buf = [0u8; READ_BUF_BYTES];
            loop {
                if r_discard.load(Ordering::Acquire) {
                    *r_samples.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                    break;
                }
                match stdout.read(&mut buf) {
                    Ok(0) => {
                        reap_if_exited(&r_child, &r_exit);
                        break;
                    }
                    Ok(n) => {
                        let reached_cap = {
                            let mut out = r_samples.lock().unwrap_or_else(|e| e.into_inner());
                            if r_discard.load(Ordering::Acquire) {
                                *out = Vec::new();
                                break;
                            }
                            decode_s16le_chunk(&buf[..n], &mut carry, &mut out, max_samples)
                        };
                        if reached_cap {
                            r_capped.store(true, Ordering::Release);
                            terminate_and_reap(&r_child, &r_exit, false);
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        reap_if_exited(&r_child, &r_exit);
                        break;
                    }
                }
            }
            let _ = done_tx.send(());
        });
    let Ok(reader) = reader else {
        terminate_and_reap(&child, &early_exit, false);
        return Err(AudioInError::Unavailable);
    };
    Ok(Recorder {
        child,
        early_exit,
        samples,
        discard,
        capped,
        done_rx: Some(done_rx),
        reader: Some(reader),
    })
}

fn exit_status_error(status: ExitStatus) -> AudioInError {
    status
        .code()
        .map_or(AudioInError::Unavailable, AudioInError::Backend)
}

fn wait_for_exit_status(
    child: &Mutex<Option<Child>>,
    early_exit: &Mutex<Option<ExitStatus>>,
    stop: &AtomicBool,
    timeout: Duration,
) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        reap_if_exited(child, early_exit);
        if let Some(status) = *early_exit.lock().unwrap_or_else(|e| e.into_inner()) {
            return Some(status);
        }
        if stop.load(Ordering::Acquire) || child.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        {
            return None;
        }
        let remaining = deadline.checked_duration_since(Instant::now())?;
        std::thread::sleep(remaining.min(POLL_STEP));
    }
}

fn join_reader_handle(
    reader: &mut Option<JoinHandle<()>>,
    done_rx: &mut Option<Receiver<()>>,
    timeout: Duration,
) -> bool {
    let Some(handle) = reader.take() else {
        return true;
    };
    let exited = match done_rx.take() {
        Some(rx) => !matches!(rx.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)),
        None => true,
    };
    if exited {
        let _ = handle.join();
    } else {
        // A non-exec wrapper grandchild still holds stdout open; detach so stop/cancel/Drop
        // cannot hang forever.
        drop(handle);
    }
    exited
}

pub(super) struct Stream {
    child: Arc<Mutex<Option<Child>>>,
    early_exit: Arc<Mutex<Option<ExitStatus>>>,
    stop: Arc<AtomicBool>,
    done_rx: Option<Receiver<()>>,
    reader: Option<JoinHandle<()>>,
}

#[cfg(test)]
impl Stream {
    pub(super) fn child_slot(&self) -> Arc<Mutex<Option<Child>>> {
        Arc::clone(&self.child)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.reader.is_none() {
            return;
        }
        self.stop.store(true, Ordering::Release);
        terminate_and_reap(&self.child, &self.early_exit, false);
        let _ = join_reader_handle(&mut self.reader, &mut self.done_rx, READER_JOIN_TIMEOUT);
    }
}

pub(super) fn spawn_stream(
    mut cmd: Command,
    mut sink: StreamFrameSink,
) -> Result<Stream, AudioInError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut proc = cmd.spawn().map_err(|err| map_spawn_error(&err))?;
    let Some(mut stdout) = proc.stdout.take() else {
        let _ = proc.kill();
        let _ = proc.wait();
        return Err(AudioInError::Unavailable);
    };
    let child = Arc::new(Mutex::new(Some(proc)));
    let early_exit = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::sync_channel(1);

    let r_child = Arc::clone(&child);
    let r_exit = Arc::clone(&early_exit);
    let r_stop = Arc::clone(&stop);
    let reader = std::thread::Builder::new()
        .name("wings-audio-stream".to_owned())
        .spawn(move || {
            let mut buf = [0u8; READ_BUF_BYTES];
            loop {
                if r_stop.load(Ordering::Acquire) {
                    break;
                }
                match stdout.read(&mut buf) {
                    Ok(0) => {
                        if !r_stop.load(Ordering::Acquire)
                            && let Some(status) = wait_for_exit_status(
                                &r_child,
                                &r_exit,
                                &r_stop,
                                READER_JOIN_TIMEOUT,
                            )
                            && !status.success()
                            && !r_stop.load(Ordering::Acquire)
                        {
                            sink.send_error(exit_status_error(status));
                        }
                        terminate_and_reap(&r_child, &r_exit, false);
                        break;
                    }
                    Ok(n) => {
                        if r_stop.load(Ordering::Acquire) {
                            break;
                        }
                        if !sink.push_s16le_bytes(&buf[..n]) {
                            terminate_and_reap(&r_child, &r_exit, false);
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        if !r_stop.load(Ordering::Acquire) {
                            let audio_err = wait_for_exit_status(
                                &r_child,
                                &r_exit,
                                &r_stop,
                                READER_JOIN_TIMEOUT,
                            )
                            .filter(|status| !status.success())
                            .map_or_else(|| map_spawn_error(&err), exit_status_error);
                            if !r_stop.load(Ordering::Acquire) {
                                sink.send_error(audio_err);
                            }
                        }
                        terminate_and_reap(&r_child, &r_exit, false);
                        break;
                    }
                }
            }
            drop(sink);
            let _ = done_tx.send(());
        });
    let Ok(reader) = reader else {
        terminate_and_reap(&child, &early_exit, false);
        return Err(AudioInError::Unavailable);
    };
    Ok(Stream {
        child,
        early_exit,
        stop,
        done_rx: Some(done_rx),
        reader: Some(reader),
    })
}

pub(super) fn start_stream(sink: StreamFrameSink) -> Result<Stream, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    #[cfg(test)]
    {
        let _ = sink;
        Err(AudioInError::Denied)
    }
    #[cfg(not(test))]
    {
        let path = std::env::var_os("PATH").ok_or(AudioInError::Unavailable)?;
        let cmd = live::resolve(&path, sink.is_live())?;
        spawn_stream(cmd, sink)
    }
}

pub(super) struct Recorder {
    child: Arc<Mutex<Option<Child>>>,
    early_exit: Arc<Mutex<Option<ExitStatus>>>,
    samples: Arc<Mutex<Vec<i16>>>,
    discard: Arc<AtomicBool>,
    capped: Arc<AtomicBool>,
    done_rx: Option<Receiver<()>>,
    reader: Option<JoinHandle<()>>,
}

/// Recording needs one of the capture tools; without any there is nothing to offer.
pub(super) fn is_supported() -> bool {
    std::env::var_os("PATH").is_some_and(|path| has_recorder_in(&path))
}

fn has_recorder_in(path: &OsStr) -> bool {
    RECORDERS
        .iter()
        .any(|(name, _)| find_executable_in(path, name).is_some())
}

pub(super) fn start() -> Result<Recorder, AudioInError> {
    if real_audio_in_denied() {
        return Err(AudioInError::Denied);
    }
    #[cfg(test)]
    {
        Err(AudioInError::Denied)
    }
    #[cfg(not(test))]
    {
        let path = std::env::var_os("PATH").ok_or(AudioInError::Unavailable)?;
        let cmd = live::resolve(&path, false)?;
        spawn_recorder(cmd, MAX_SAMPLES)
    }
}

impl Recorder {
    fn join_reader(&mut self, timeout: Duration) -> bool {
        // On timeout the caller stores `discard = true` under `self.samples` after taking
        // buffered audio so a waking detached reader cannot wipe it first.
        join_reader_handle(&mut self.reader, &mut self.done_rx, timeout)
    }

    fn teardown(&mut self, discard: bool) -> (Vec<i16>, Option<ExitStatus>) {
        if self.reader.is_none() {
            return (Vec::new(), None);
        }
        if discard {
            self.discard.store(true, Ordering::Release);
        }
        terminate_and_reap(&self.child, &self.early_exit, !discard);
        let exited = self.join_reader(READER_JOIN_TIMEOUT);
        let early = *self.early_exit.lock().unwrap_or_else(|e| e.into_inner());
        let samples = {
            let mut slot = self.samples.lock().unwrap_or_else(|e| e.into_inner());
            let taken = std::mem::take(&mut *slot);
            if !exited {
                self.discard.store(true, Ordering::Release);
            }
            if discard { Vec::new() } else { taken }
        };
        (samples, early)
    }

    pub(super) fn stop(mut self) -> Result<Vec<i16>, AudioInError> {
        let (samples, early) = self.teardown(false);
        if samples.is_empty()
            && !self.capped.load(Ordering::Acquire)
            && let Some(status) = early
            && !status.success()
        {
            return Err(exit_status_error(status));
        }
        Ok(samples)
    }

    pub(super) fn cancel(mut self) {
        let _ = self.teardown(true);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.teardown(true);
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
