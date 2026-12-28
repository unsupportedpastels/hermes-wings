//! Whether this computer starts its Hermes gateway at login (`electron/gateway-service.ts`).
//!
//! Everything is asked of the installed `hermes` command, for the default agent. Turning it off
//! never stops a running gateway. The caller decides whether the page may ask at all: only one
//! connected to this computer's own gateway may.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const GATEWAY: [&str; 3] = ["--profile", "default", "gateway"];
const STATUS: &[&str] = &["service-status", "--json"];
const ENABLE: &[&str] = &["install", "--start-on-login", "--no-start-now"];
const DECLINE: &[&str] = &["install", "--decline"];
/// `--keep-running` turns off login start only; chats that run now are left alone.
const DISABLE: &[&str] = &["uninstall", "--decline", "--keep-running"];

const STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const CHANGE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_OUTPUT: u64 = 256 * 1024;

/// Changes from two windows never interleave, and a read waits for a change.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

type Run<'a> = &'a dyn Fn(&[&str], Duration) -> Result<Output, String>;

/// Nothing to change here: the page shows the setting as unavailable.
pub fn unsupported() -> Value {
    json!({
        "available": false, "backend": null, "installed": false, "enabled": false,
        "choice": null, "managed": false, "reason": "unsupported",
    })
}

/// The installed command: on `PATH`, where the installer links it, or in the managed checkout.
/// Desktop apps on macOS and Linux often start without the shell's `PATH`.
fn find_hermes() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "hermes.exe"
    } else {
        "hermes"
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/bin"));
    }
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    let venv = if cfg!(windows) {
        "venv/Scripts"
    } else {
        "venv/bin"
    };
    for home in crate::hermes_home::all_protected_hermes_homes() {
        dirs.push(home.join("hermes-agent").join(venv));
    }
    let found = |dir: PathBuf| Some(dir.join(name)).filter(|p| p.is_absolute() && p.is_file());
    dirs.into_iter().find_map(found)
}

fn drain(source: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut raw = Vec::new();
        let _ = source.take(MAX_OUTPUT).read_to_end(&mut raw);
        String::from_utf8_lossy(&raw).into_owned()
    })
}

fn run_command(program: &Path, args: &[&str], limit: Duration) -> Result<Output, String> {
    let mut cmd = Command::new(program);
    cmd.args(GATEWAY).args(args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The hermes command took too long.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = |h: Option<std::thread::JoinHandle<String>>| {
        h.and_then(|h| h.join().ok()).unwrap_or_default()
    };
    Ok(Output {
        code: status.code().unwrap_or(-1),
        stdout: text(out),
        stderr: text(err),
    })
}

fn failure(what: &str, out: &Output) -> String {
    let last = out.stderr.lines().rfind(|l| !l.trim().is_empty());
    let detail = last.map_or_else(String::new, |l| format!(": {}", l.trim()));
    format!("hermes gateway {what} failed (exit {}){detail}", out.code)
}

/// The last JSON line, with only the fields and values the page knows.
fn parse(stdout: &str) -> Option<Value> {
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| l.starts_with('{'))?;
    let raw: Value = serde_json::from_str(line).ok()?;
    let (available, installed) = (raw["available"].as_bool()?, raw["installed"].as_bool()?);
    let known = |key: &str, values: &[&str]| {
        let value = raw[key].as_str().filter(|v| values.contains(v));
        value.map(str::to_owned)
    };
    Some(json!({
        "available": available,
        "backend": known("backend", &["launchd", "systemd", "windows"]),
        "installed": installed,
        // Older commands omit it; for them an installed service was always an enabled one.
        "enabled": raw["enabled"].as_bool().unwrap_or(installed),
        "choice": known("choice", &["decline", "install"]),
        "managed": raw["managed"] == true,
        "reason": raw["reason"].as_str().filter(|r| !r.is_empty()),
    }))
}

fn read(run: Run<'_>) -> Result<Value, String> {
    let out = run(STATUS, STATUS_TIMEOUT)?;
    let older = [
        "'service-status' is not a",
        "invalid choice",
        "unrecognized arguments",
    ];
    if out.code == 2 && older.iter().any(|words| out.stderr.contains(words)) {
        return Ok(unsupported());
    }
    if out.code != 0 {
        return Err(failure("service-status", &out));
    }
    parse(&out.stdout).ok_or_else(|| "The login service status could not be read.".to_owned())
}

fn change(run: Run<'_>, on: bool) -> Result<Value, String> {
    let args = if on {
        ENABLE
    } else {
        let now = read(run)?;
        if now["installed"] == true || now["enabled"] == true {
            DISABLE
        } else {
            DECLINE
        }
    };
    let out = run(args, CHANGE_TIMEOUT)?;
    if out.code != 0 {
        return Err(failure(args[0], &out));
    }
    let next = read(run)?;
    // The command can succeed and still leave login start as it was.
    if next["enabled"] != on {
        let (now, wanted) = if on { ("off", "on") } else { ("on", "off") };
        return Err(format!(
            "Start at login is still {now} after trying to turn it {wanted}."
        ));
    }
    Ok(next)
}

/// Whether the default agent's login service is there, read from its file alone. The command knows
/// more, but starting it with every app start costs too much. `None` where there is no such file.
pub fn is_installed() -> Option<bool> {
    let file = if cfg!(target_os = "macos") {
        "Library/LaunchAgents/ai.hermes.gateway.plist"
    } else if cfg!(target_os = "linux") {
        ".config/systemd/user/hermes-gateway.service"
    } else {
        return None;
    };
    let home = dirs::home_dir().filter(|_| !crate::real_web_view_denied())?;
    Some(home.join(file).is_file())
}

/// Reads the state (`None`) or turns login start on or off. Blocks for as long as the command runs.
pub fn request(set: Option<bool>) -> Result<Value, String> {
    let program = find_hermes().filter(|_| !crate::real_web_view_denied());
    let Some(program) = program else {
        return Ok(unsupported());
    };
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let run = |args: &[&str], limit| run_command(&program, args, limit);
    match set {
        None => read(&run),
        Some(on) => change(&run, on),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn answer(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn an_older_command_is_unsupported_and_a_broken_one_is_an_error() {
        let older = |_: &[&str], _| Ok(answer(2, "", "hermes: 'service-status' is not a `x`"));
        assert_eq!(read(&older).unwrap()["reason"], "unsupported");
        let broken = |_: &[&str], _| Ok(answer(1, "", "Traceback\nboom\n"));
        assert!(read(&broken).unwrap_err().ends_with("(exit 1): boom"));
        let status =
            parse("note\n{\"available\":true,\"installed\":true,\"backend\":\"x\"}\n").unwrap();
        assert!(status["enabled"] == true && status["backend"].is_null());
    }

    #[test]
    fn turning_it_off_keeps_the_gateway_running_and_a_change_that_did_not_land_fails() {
        let (on, stuck) = (Cell::new(true), Cell::new(false));
        let calls = RefCell::new(Vec::new());
        let run = |args: &[&str], _| {
            calls.borrow_mut().push(args.join(" "));
            match args[0] {
                "service-status" => {
                    let on = on.get();
                    let line = json!({ "available": true, "installed": on, "enabled": on });
                    return Ok(answer(0, &line.to_string(), ""));
                }
                verb if !stuck.get() => on.set(verb == "install" && !args.contains(&"--decline")),
                _ => {}
            }
            Ok(answer(0, "", ""))
        };
        assert_eq!(change(&run, false).unwrap()["enabled"], false);
        assert_eq!(calls.borrow()[1], "uninstall --decline --keep-running");
        assert_eq!(change(&run, true).unwrap()["enabled"], true);
        stuck.set(true);
        assert!(change(&run, false).unwrap_err().contains("still on"));
    }
}
