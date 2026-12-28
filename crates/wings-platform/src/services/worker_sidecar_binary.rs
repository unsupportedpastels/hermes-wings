//! Locating, verifying, and running the `hermes-worker` executable.

use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const OUTPUT_CAP_BYTES: usize = 64 * 1024;
const EXIT_POLL: Duration = Duration::from_millis(20);
/// How long to wait for output after exit; a service it started may keep the pipes open.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);
const BINARY_NAME: &str = if cfg!(windows) {
    "hermes-worker.exe"
} else {
    "hermes-worker"
};

/// A pinned release of `hermes-worker`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSpec {
    pub url: String,
    pub sha256: String,
    pub version: String,
}

/// Exit code and capped output of one `hermes-worker` run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Compares names with digit runs ordered by value (`0.10.0` after `0.9.0`).
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
        let (na, nb) = (digits(a), digits(b));
        let order = if na > 0 && nb > 0 {
            let (da, db) = (
                a[..na].trim_start_matches('0'),
                b[..nb].trim_start_matches('0'),
            );
            (a, b) = (&a[na..], &b[nb..]);
            da.len().cmp(&db.len()).then_with(|| da.cmp(db))
        } else {
            (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
            x.cmp(&y)
        };
        if order.is_ne() {
            return order;
        }
    }
}

fn install_root(hermes_home: &Path) -> PathBuf {
    hermes_home.join("tools").join("hermes-worker")
}

/// Finds the newest `<home>/tools/hermes-worker/<version>/` binary, or one directly in that folder.
pub fn find_worker_binary(hermes_home: &Path) -> Option<PathBuf> {
    let root = install_root(hermes_home);
    let mut versions: Vec<String> = std::fs::read_dir(&root)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    versions.sort_by(|a, b| natural_cmp(b, a));
    versions
        .iter()
        .map(|version| root.join(version).join(BINARY_NAME))
        .chain([root.join(BINARY_NAME)])
        .find(|path| path.is_file())
}

fn decode_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Fetches the pinned release with `fetch`, verifies its SHA-256, and installs it under `hermes_home`.
pub fn install_worker_binary(
    spec: &DownloadSpec,
    hermes_home: &Path,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<PathBuf, String> {
    let version = spec.version.trim();
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if matches!(version, "" | "." | "..") || !version.bytes().all(valid) {
        return Err("Invalid hermes-worker version.".into());
    }
    let expected = decode_sha256(&spec.sha256)
        .ok_or("Pinned hermes-worker SHA-256 must be 64 hex characters.")?;
    let url = url::Url::parse(&spec.url).map_err(|_| "Invalid hermes-worker download URL.")?;
    if url.scheme() != "https" {
        return Err("hermes-worker download URL must use https://.".into());
    }
    let matches = |bytes: &[u8]| Sha256::digest(bytes).as_slice() == expected;
    let dir = install_root(hermes_home).join(version);
    let target = dir.join(BINARY_NAME);
    if std::fs::read(&target).is_ok_and(|bytes| matches(&bytes)) {
        return Ok(target);
    }
    let bytes = fetch(url.as_str())?;
    if !matches(&bytes) {
        return Err("Downloaded hermes-worker binary failed SHA-256 verification.".into());
    }
    let tmp = dir.join(format!(".{BINARY_NAME}.tmp-{}", uuid::Uuid::new_v4()));
    let written = (|| {
        crate::app_log::ensure_dir(&dir)?;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o755);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &target)
    })();
    written.map_err(|e: std::io::Error| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not install hermes-worker: {e}")
    })?;
    Ok(target)
}

/// The child environment: everything except credentials and Hermes/Electron internals.
/// A non-blank `HERMES_HOME` is kept so the worker resolves the same home.
pub(super) fn sanitized_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let keep = |name: &OsStr, value: &OsStr| {
        let name = name.to_string_lossy().to_ascii_uppercase();
        if name == "HERMES_HOME" {
            return !value.to_string_lossy().trim().is_empty();
        }
        let secret = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];
        !secret.iter().any(|word| name.contains(word))
            && !name.ends_with("_KEY")
            && !name.starts_with("HERMES_")
            && !name.starts_with("ELECTRON_")
    };
    vars.into_iter().filter(|(k, v)| keep(k, v)).collect()
}

/// Runs `hermes-worker` without a shell, passing `stdin` only through its pipe.
/// Refused while [`crate::real_web_view_denied`] is active so tests never start a real worker.
pub fn run_worker_command(
    binary: &Path,
    args: &[String],
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<CommandOutput, String> {
    if crate::real_web_view_denied() {
        return Err("hermes-worker is disabled in isolated mode.".into());
    }
    run_process(binary, args, stdin, timeout)
}

/// Drains `pipe` to its end, keeping at most [`OUTPUT_CAP_BYTES`].
fn collect(mut pipe: impl Read + Send + 'static, done: mpsc::Sender<()>) -> Arc<Mutex<Vec<u8>>> {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let sink = kept.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = pipe.read(&mut chunk) {
            let mut out = sink.lock().unwrap_or_else(|e| e.into_inner());
            let room = OUTPUT_CAP_BYTES - out.len();
            out.extend_from_slice(&chunk[..n.min(room)]);
        }
        let _ = done.send(());
    });
    kept
}

pub(super) fn run_process(
    binary: &Path,
    args: &[String],
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<CommandOutput, String> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .env_clear()
        .envs(sanitized_env(std::env::vars_os()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let start_error = |e: std::io::Error| format!("Could not run hermes-worker: {e}");
    let mut child = cmd.spawn().map_err(start_error)?;
    if let Some(mut pipe) = child.stdin.take() {
        let input = stdin.unwrap_or_default().as_bytes().to_vec();
        std::thread::spawn(move || pipe.write_all(&input));
    }
    let (done, finished) = mpsc::channel();
    let stdout = child.stdout.take().map(|p| collect(p, done.clone()));
    let stderr = child.stderr.take().map(|p| collect(p, done));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                let verb = args.first().map_or("command", String::as_str);
                return Err(match outcome {
                    Err(e) => start_error(e),
                    Ok(_) => format!("hermes-worker {verb} timed out."),
                });
            }
        }
    };
    let grace = Instant::now() + OUTPUT_GRACE;
    for _ in 0..2 {
        let _ = finished.recv_timeout(grace.saturating_duration_since(Instant::now()));
    }
    let read = |buf: Option<Arc<Mutex<Vec<u8>>>>| {
        buf.map_or_else(String::new, |b| {
            String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
        })
    };
    Ok(CommandOutput {
        code: status.code().unwrap_or(1),
        stdout: read(stdout),
        stderr: read(stderr),
    })
}
