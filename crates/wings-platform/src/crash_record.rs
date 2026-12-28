//! Remembers why the app died: the reason, the place in the code, the version and the time.
//!
//! Only two things count as a crash: a panic that ended the app, and a fault signal such as a bad
//! memory access. A run that just stopped (killed by the system, a log-out, a power cut) leaves
//! neither, so it is written to the log and never called a crash. Panic texts are never kept: they
//! can quote what a user typed.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::app_log::{append_line_in, atomic_write_0600, config_dir, read_regular_limited};

const RUN_FILE: &str = "last-run.json";
const PANIC_FILE: &str = "last-panic.json";
const SIGNAL_FILE: &str = "last-signal";
/// Kept until the next crash.
const CRASH_FILE: &str = "last-crash.json";
const MAX_BYTES: u64 = 4 * 1024;
const PANIC: &str = "panic";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crash {
    /// "panic", or the name of the signal.
    pub reason: String,
    pub place: Option<String>,
    pub version: String,
    /// Unix milliseconds.
    pub at: u64,
}

struct Run {
    dir: PathBuf,
    version: String,
    main: ThreadId,
    panicked: AtomicBool,
}

static RUN: OnceLock<Run> = OnceLock::new();

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn read(dir: &Path, name: &str) -> Value {
    let raw = read_regular_limited(&dir.join(name), MAX_BYTES).ok();
    raw.and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

fn write(dir: &Path, name: &str, value: &Value) {
    let _ = atomic_write_0600(&dir.join(name), value.to_string().as_bytes());
}

/// The source file without the folders of the computer that built the app.
fn short_place(file: &str) -> String {
    let file = file.replace('\\', "/");
    let after = |mark: &str, skip: usize| {
        let rest = &file[file.rfind(mark)? + mark.len()..];
        rest.splitn(skip + 1, '/').nth(skip).map(str::to_owned)
    };
    let known = after("/registry/src/", 1)
        .or_else(|| after("/rustc/", 1))
        .or_else(|| after("/crates/", 0))
        .or_else(|| file.strip_prefix("crates/").map(str::to_owned));
    let name = || file.rsplit('/').next().unwrap_or_default().to_owned();
    known.unwrap_or_else(name)
}

fn on_panic(run: &Run, info: &std::panic::PanicHookInfo<'_>) {
    let place = info
        .location()
        .map(|at| format!("{}:{}", short_place(at.file()), at.line()));
    let place = place.unwrap_or_else(|| "unknown".to_owned());
    // "Cannot unwind" follows the panic that matters and only names the standard library.
    let again = run.panicked.swap(true, Ordering::SeqCst);
    if again && place.starts_with("library/") {
        return;
    }
    let main = std::thread::current().id() == run.main;
    let (version, at) = (&run.version, now_ms());
    write(
        &run.dir,
        PANIC_FILE,
        &json!({ "place": place, "version": version, "at": at, "main": main }),
    );
    let thread = if main { "main" } else { "background" };
    let line = format!("[crash] panic at {place} ({thread} thread, v{version})");
    let _ = append_line_in(&run.dir, &line);
}

/// Reads what the last run left behind. `Some` only when it crashed.
fn last_crash(dir: &Path, version: &str) -> Option<Crash> {
    let run = read(dir, RUN_FILE);
    if run["state"] != "running" {
        return None;
    }
    let ran = run["version"].as_str().unwrap_or("unknown").to_owned();
    let path = dir.join(SIGNAL_FILE);
    let signal = read_regular_limited(&path, MAX_BYTES).unwrap_or_default();
    let signal = String::from_utf8_lossy(&signal).trim().to_owned();
    let panic = read(dir, PANIC_FILE);
    let place = panic["place"].as_str().map(str::to_owned);
    let died_at = || {
        let changed = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
        let since = changed.duration_since(UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    };
    // Replacing the app's file while it runs can end it this way.
    let updated = signal == "SIGBUS" && ran != version;
    let crash = if !signal.is_empty() && !updated {
        // A panic that cannot unwind ends in an abort; its place is the one that counts.
        let panicked = signal == "SIGABRT" && place.is_some();
        Some(Crash {
            reason: if panicked { PANIC.to_owned() } else { signal },
            place: place.filter(|_| panicked),
            version: ran,
            at: died_at().unwrap_or_default(),
        })
    } else if panic["main"] == true && !updated {
        Some(Crash {
            reason: PANIC.to_owned(),
            place,
            version: ran,
            at: panic["at"].as_u64().unwrap_or_default(),
        })
    } else {
        None
    };
    let line = match &crash {
        Some(c) => {
            let place = c.place.as_deref().unwrap_or("an unknown place");
            format!(
                "[crash] the last run (v{}) ended by {} at {place}",
                c.version, c.reason
            )
        }
        None => "[crash] the last run was ended from outside, not by a crash".to_owned(),
    };
    let _ = append_line_in(dir, &line);
    crash
}

/// Tells how the last run crashed and starts the record of this one.
fn turn_over(dir: &Path, version: &str) -> Option<Crash> {
    let crash = last_crash(dir, version);
    if let Some(c) = &crash {
        let record =
            json!({ "reason": c.reason, "place": c.place, "version": c.version, "at": c.at });
        write(dir, CRASH_FILE, &record);
    }
    for name in [PANIC_FILE, SIGNAL_FILE] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let running = json!({ "state": "running", "version": version, "startedAt": now_ms() });
    write(dir, RUN_FILE, &running);
    crash
}

fn begin_in(dir: PathBuf, version: &str) -> Option<Crash> {
    let crash = turn_over(&dir, version);
    let run = Run {
        dir,
        version: version.to_owned(),
        main: std::thread::current().id(),
        panicked: AtomicBool::new(false),
    };
    if RUN.set(run).is_ok()
        && let Some(run) = RUN.get()
    {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            on_panic(run, info);
            before(info);
        }));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        signals::watch(&run.dir.join(SIGNAL_FILE));
    }
    crash
}

/// Starts watching this run and tells how the last one crashed, if it did. Call it once, on the
/// main thread, in the only running copy of the app.
pub fn begin(version: &str) -> Option<Crash> {
    begin_in(config_dir()?, version)
}

/// This run ends because it was asked to: a quit, a restart or an update.
pub fn mark_clean() {
    if let Some(run) = RUN.get() {
        let clean = json!({ "state": "clean", "version": run.version });
        write(&run.dir, RUN_FILE, &clean);
    }
}

/// Fault signals, caught just long enough to write down their name.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod signals {
    use std::ffi::c_void;
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicI32, Ordering};

    const SIGBUS: i32 = if cfg!(target_os = "macos") { 10 } else { 7 };
    const FAULTS: [(i32, &str); 6] = [
        (4, "SIGILL"),
        (5, "SIGTRAP"),
        (6, "SIGABRT"),
        (8, "SIGFPE"),
        (SIGBUS, "SIGBUS"),
        (11, "SIGSEGV"),
    ];
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = 0x0001 | 0x0004;
    /// `SA_ONSTACK | SA_RESETHAND`.
    #[cfg(target_os = "linux")]
    const FLAGS: i32 = 0x0800_0000 | i32::MIN;

    static FILE: AtomicI32 = AtomicI32::new(-1);

    #[cfg(target_os = "macos")]
    #[repr(C)]
    struct Action {
        handler: extern "C" fn(i32),
        mask: u32,
        flags: i32,
    }

    #[cfg(target_os = "linux")]
    #[repr(C)]
    struct Action {
        handler: extern "C" fn(i32),
        mask: [u64; 16],
        flags: i32,
        restorer: usize,
    }

    // SAFETY: These declarations match the C library of 64-bit macOS and Linux.
    unsafe extern "C" {
        fn sigaction(signal: i32, new: *const Action, old: *mut c_void) -> i32;
        fn write(fd: i32, buf: *const c_void, len: usize) -> isize;
        fn raise(signal: i32) -> i32;
    }

    extern "C" fn on_fault(signal: i32) {
        let fd = FILE.swap(-1, Ordering::SeqCst);
        if let Some((_, name)) = FAULTS.iter().find(|(n, _)| *n == signal)
            && fd >= 0
        {
            // SAFETY: `write` may be called in a signal handler; `name` is a static string.
            unsafe { write(fd, name.as_ptr().cast(), name.len()) };
        }
        // SAFETY: `raise` may be called in a signal handler. The handler was reset when it was
        // entered, so the signal now does what it always did, crash report included.
        unsafe { raise(signal) };
    }

    pub(super) fn watch(path: &Path) {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let Ok(file) = options.open(path) else {
            return;
        };
        // Open for as long as the app runs: a crash is no time to open files.
        FILE.store(file.into_raw_fd(), Ordering::SeqCst);
        for (signal, _) in FAULTS {
            let action = Action {
                handler: on_fault,
                #[cfg(target_os = "macos")]
                mask: 0,
                #[cfg(target_os = "linux")]
                mask: [0; 16],
                flags: FLAGS,
                #[cfg(target_os = "linux")]
                restorer: 0,
            };
            // SAFETY: `action` is a complete `struct sigaction` that outlives the call.
            unsafe { sigaction(signal, &raw const action, std::ptr::null_mut()) };
        }
    }
}

#[cfg(test)]
#[path = "crash_record_tests.rs"]
mod tests;
