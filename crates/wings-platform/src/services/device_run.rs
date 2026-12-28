//! Runs one `device.exec` script (Desktop `electron/user-device/executor.ts`): the shell with the
//! script as one argument, input piped in, output and errors in one buffer that keeps the last
//! part, a time limit, and an end that reaches every process the script started.
//!
//! The script, its input and its output are never logged, and nothing here has a `Debug` form.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "device_tree_unix.rs"]
mod tree;
#[cfg(windows)]
#[path = "device_tree_windows.rs"]
mod tree;

use tree::Tree;

/// The last this many bytes of output are kept.
const OUTPUT_CAP: usize = 1024 * 1024;
/// How long output is still collected after the shell ends. A job it left in the background
/// holds the pipe open.
const DRAIN: Duration = Duration::from_millis(250);
/// A process that cannot be killed must not hold the answer back for longer.
const GIVE_UP: Duration = Duration::from_secs(2);
/// How often the processes of a script are looked up while it runs: soon after its start, then
/// ever less, down to this.
const LOOK: Duration = Duration::from_millis(500);
const LOOK_FIRST: Duration = Duration::from_millis(20);
const TIMED_OUT: i32 = 124;
const NOT_STARTED: i32 = 127;
const CANCELLED: i32 = 130;

/// Goes into a folder, then becomes a shell running the script. Folder and script are arguments:
/// neither is ever put into shell text.
#[cfg(not(windows))]
const NO_FOLDER: &str = "126";
#[cfg(not(windows))]
const IN_FOLDER: &str = "cd -- \"$1\" || exit \"$2\"; exec \"$0\" -c \"$3\"";

/// The same on Windows, where a command line is one text that Git Bash takes apart by rules of its
/// own: it drops backslashes, and silently cuts an argument after some thousand letters. Variables
/// arrive as they are. They are gone before the script starts.
#[cfg(windows)]
const FROM_VARIABLES: &str = "set -- \"$WINGS_DEVICE_FOLDER\" \"$WINGS_DEVICE_SCRIPT\"; \
     unset WINGS_DEVICE_FOLDER WINGS_DEVICE_SCRIPT; \
     if [ -n \"$1\" ]; then cd -- \"$1\" || exit 126; fi; exec \"$BASH\" -c \"$2\"";
#[cfg(windows)]
const SCRIPT: &str = "WINGS_DEVICE_SCRIPT";
#[cfg(windows)]
const FOLDER: &str = "WINGS_DEVICE_FOLDER";

pub(super) struct Spec {
    pub(super) shell: PathBuf,
    pub(super) command: String,
    pub(super) login: bool,
    /// As the shell writes it: Git Bash form on Windows.
    pub(super) cwd: Option<String>,
    pub(super) stdin: Option<String>,
    pub(super) limit: Duration,
    pub(super) env: Vec<(OsString, OsString)>,
    /// Where the shell starts.
    pub(super) home: PathBuf,
}

pub(super) struct Outcome {
    pub(super) output: String,
    pub(super) exit_code: i32,
    pub(super) truncated: bool,
}

const RUNS: u8 = 0;
const KILLED: u8 = 1;

enum Tell {
    Output(Vec<u8>),
    OutputEnded,
    Exited(i32),
    Cancel,
}

/// A started script and everything it started. Dropping it ends them.
pub(super) struct Running {
    tree: Arc<Tree>,
    state: Arc<AtomicU8>,
    tell: Sender<Tell>,
}

impl Running {
    /// Ends every process of it, now.
    pub(super) fn kill(&self) {
        self.state.store(KILLED, Ordering::Release);
        // Said first, or the end it causes could be taken for the script's own.
        let _ = self.tell.send(Tell::Cancel);
        self.tree.kill();
    }

    pub(super) fn cancel(&self) {
        self.kill();
    }

    pub(super) fn was_killed(&self) -> bool {
        self.state.load(Ordering::Acquire) == KILLED
    }

    /// Whether anything it started still runs. Ask only once the shell has ended.
    pub(super) fn alive(&self) -> bool {
        self.tree.alive()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The end of a stream.
#[derive(Default)]
struct Tail {
    bytes: VecDeque<u8>,
    truncated: bool,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend(chunk);
        let excess = self.bytes.len().saturating_sub(OUTPUT_CAP);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.truncated = true;
        }
    }

    fn text(mut self) -> String {
        let truncated = self.truncated;
        let bytes = self.bytes.make_contiguous();
        // The cut can fall inside a character.
        let half = |b: &&u8| truncated && **b & 0xc0 == 0x80;
        let start = bytes.iter().take(3).take_while(half).count();
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }
}

fn command(spec: &Spec) -> Command {
    let mut cmd = Command::new(&spec.shell);
    cmd.arg(if spec.login { "-lc" } else { "-c" });
    #[cfg(windows)]
    cmd.arg(FROM_VARIABLES);
    #[cfg(not(windows))]
    match &spec.cwd {
        Some(dir) => {
            cmd.arg(IN_FOLDER)
                .arg(&spec.shell)
                .args([dir.as_str(), NO_FOLDER, &spec.command])
        }
        None => cmd.arg(&spec.command),
    };
    cmd.env_clear()
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .current_dir(&spec.home);
    #[cfg(windows)]
    cmd.env(SCRIPT, &spec.command)
        .env(FOLDER, spec.cwd.as_deref().unwrap_or_default());
    cmd
}

/// Starts `spec`. `done` gets the result on another thread, once. An error means that nothing
/// was started.
pub(super) fn start(
    mut spec: Spec,
    done: impl FnOnce(Outcome) + Send + 'static,
) -> Result<Running, String> {
    let plain = |error: std::io::Error| error.to_string();
    let (mut output, sink) = std::io::pipe().map_err(plain)?;
    let mut cmd = command(&spec);
    cmd.stdin(Stdio::piped())
        .stdout(sink.try_clone().map_err(plain)?)
        .stderr(sink);
    let (tree, input) = Tree::spawn(&mut cmd).map_err(plain)?;
    // It holds this side's copy of the output pipe, which would never end.
    drop(cmd);
    let tree = Arc::new(tree);
    let (tell, told) = channel();
    let state = Arc::new(AtomicU8::new(RUNS));
    let running = Running {
        tree: tree.clone(),
        state: state.clone(),
        tell: tell.clone(),
    };
    let named = |name: &str| thread::Builder::new().name(name.to_owned());

    let stdin = spec.stdin.take().unwrap_or_default();
    named("wings-device-in")
        .spawn(move || {
            // A script that does not read its input closes the pipe early.
            if let Some(mut input) = input {
                let _ = input.write_all(stdin.as_bytes());
            }
        })
        .map_err(plain)?;
    let say = tell.clone();
    named("wings-device-out")
        .spawn(move || {
            let mut chunk = [0_u8; 16 * 1024];
            // After the result is out this keeps reading, so that a background job never blocks
            // on a full pipe. What it says goes nowhere.
            while let Ok(count) = output.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                let _ = say.send(Tell::Output(chunk[..count].to_vec()));
            }
            let _ = say.send(Tell::OutputEnded);
        })
        .map_err(plain)?;
    let looks = Arc::downgrade(&tree);
    named("wings-device-look")
        .spawn(move || {
            let mut pause = LOOK_FIRST;
            loop {
                thread::sleep(pause);
                if !looks.upgrade().is_some_and(|tree| tree.look()) {
                    break;
                }
                pause = (pause * 2).min(LOOK);
            }
        })
        .map_err(plain)?;
    let waits = tree.clone();
    named("wings-device-wait")
        .spawn(move || {
            let code = waits.wait();
            // Now, not at the next look: what it left behind may be about to detach.
            waits.look();
            let _ = tell.send(Tell::Exited(code));
        })
        .map_err(plain)?;
    let limit = spec.limit;
    named("wings-device-run")
        .spawn(move || {
            let (mut tail, mut exit) = (Tail::default(), None);
            let (mut open, mut stopped) = (true, None);
            let mut due = Instant::now() + limit;
            while exit.is_none() || open {
                match told.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(Tell::Output(chunk)) => tail.push(&chunk),
                    Ok(Tell::OutputEnded) => open = false,
                    Ok(Tell::Exited(code)) => {
                        exit = Some(code);
                        due = Instant::now() + DRAIN;
                    }
                    Ok(Tell::Cancel) if stopped.is_none() => {
                        stopped = Some((CANCELLED, "\n[Command cancelled]".to_owned()));
                        due = Instant::now() + GIVE_UP;
                    }
                    Ok(Tell::Cancel) => {}
                    Err(RecvTimeoutError::Timeout) if exit.is_none() && stopped.is_none() => {
                        let note = format!(
                            "\n[Command timed out after {}s]",
                            limit.as_secs_f64().round()
                        );
                        stopped = Some((TIMED_OUT, note));
                        due = Instant::now() + GIVE_UP;
                        state.store(KILLED, Ordering::Release);
                        tree.kill();
                    }
                    Err(_) => break,
                }
            }
            drop(told);
            let truncated = tail.truncated;
            let mut output = tail.text();
            let mut exit_code = exit.unwrap_or(NOT_STARTED);
            if let Some((code, note)) = stopped {
                exit_code = code;
                output.push_str(&note);
            }
            // Its own share of the tree goes first, or the run could never be closed.
            drop(tree);
            done(Outcome {
                output,
                exit_code,
                truncated,
            });
        })
        .map_err(plain)?;
    Ok(running)
}

#[cfg(all(test, unix))]
#[path = "device_run_tests.rs"]
mod tests;
#[cfg(all(test, windows))]
#[path = "device_run_windows_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "device_crash_tests.rs"]
mod crash;
