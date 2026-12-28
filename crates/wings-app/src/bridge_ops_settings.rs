//! Host answers for Settings controls that have no gateway route: attachment
//! size, startup machine, updates, uninstall, backend restart, link titles and
//! idle time. Nothing here reports success for work it did not do.

use super::{Rx, Up, arg_str, os_denied, reg_err, reg_ok, store_dir};
use crate::upstream::bridge_ops::themes::{atomic_write_0600, open_regular_readonly};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use wings_i18n::host_bridge as copy;
use wings_platform::external_terminal as term;
use wings_protocol::core::attachment_limit as limit;

const READ_MAX_FILE: &str = "data-url-read-max.json";
const RESTART_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PIPE_BYTES: u64 = 64 * 1024;

fn refused(msg: &str) -> Value {
    json!({ "bridgeError": msg })
}
pub(super) fn handle(up: &Up, method: &str, args: &[Value]) -> Option<Value> {
    Some(match method {
        "dataUrlReadMax.get" => read_max_json(),
        "dataUrlReadMax.set" => set_read_max(settings_dir(up).as_deref(), args),
        "connections.setLaunchMode" => set_launch_mode(up, args),
        "updates.check" => updates_check(),
        "updates.apply" => {
            json!({ "ok": false, "error": "unsupported", "message": copy::UPDATES_UNSUPPORTED })
        }
        "uninstall.summary" => uninstall_summary(std::env::current_exe().ok().as_deref()),
        "uninstall.run" => {
            json!({ "ok": false, "error": "externally-managed", "message": copy::UNINSTALL_EXTERNAL })
        }
        "uninstall.openAppsSettings" => open_apps_settings(),
        "recycleBackend" => recycle(up, args),
        "presence.get" => json!({ "idleSeconds": wings_platform::idle::seconds() }),
        "library.start" | "library.poll" | "library.leave" | "library.snapshot" => {
            return crate::upstream::library_index::handle_bridge(up, method, args);
        }
        "fetchLinkTitle" => {
            let url = arg_str(args, 0).unwrap_or("").to_owned();
            let title = wings_protocol::marketplace::fetch_link_title_async(url);
            let rt = crate::live_rest::shared_runtime();
            Value::String(rt.map(|rt| rt.block_on(title)).unwrap_or_default())
        }
        _ => return None,
    })
}

/// Runs a call that may wait on the network, a browser or a process on its own thread.
pub(super) fn spawn_call(up: &Arc<Up>, method: &str, args: &[Value]) -> Rx {
    let (tx, rx) = async_channel::bounded(1);
    let (up, name, args) = (Arc::clone(up), method.to_owned(), args.to_vec());
    let failed = tx.clone();
    let run = move || {
        let out = super::handle_bridge_call(&up, &name, &args);
        let _ = tx.send_blocking(out.unwrap_or(Value::Null));
    };
    let b = std::thread::Builder::new().name("wings-bridge-call".into());
    if b.spawn(run).is_err() {
        let _ = failed.try_send(json!({ "bridgeError": "Cannot start a worker." }));
    }
    rx
}

fn settings_dir(up: &Up) -> Option<PathBuf> {
    store_dir(up).or_else(crate::upstream::connection_store::default_dir)
}
fn read_max_json() -> Value {
    json!({ "maxMb": limit::max_mb(), "defaultMaxMb": limit::DEFAULT_MB, "maxBytes": limit::max_bytes() })
}
/// Production startup, once the keychain is registered.
pub(crate) fn start() {
    super::cloud::register_renewer();
    load_read_max(crate::upstream::connection_store::default_dir().as_deref());
}
/// Applies the saved attachment size. Missing or unreadable means the default.
fn load_read_max(dir: Option<&Path>) {
    let read = |d: &Path| {
        let (file, _) = open_regular_readonly(&d.join(READ_MAX_FILE)).ok()?;
        let mut text = String::new();
        file.take(4096).read_to_string(&mut text).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["maxMb"].as_f64()
    };
    if let Some(mb) = dir.and_then(read) {
        limit::set_max_mb(limit::clamp_mb(mb));
    }
}
fn set_read_max(dir: Option<&Path>, args: &[Value]) -> Value {
    let Some(mb) = args.first().and_then(Value::as_f64) else {
        return refused(copy::BAD_READ_MAX);
    };
    let mb = limit::clamp_mb(mb);
    let body = json!({ "maxMb": mb }).to_string();
    let saved = dir.map(|d| atomic_write_0600(&d.join(READ_MAX_FILE), body.as_bytes()));
    if !saved.is_some_and(|r| r.is_ok()) {
        return refused(copy::SAVE_FAILED);
    }
    limit::set_max_mb(mb);
    read_max_json()
}
fn set_launch_mode(up: &Up, args: &[Value]) -> Value {
    let primary = match arg_str(args, 0) {
        Some("primary") => true,
        Some("last-used") => false,
        _ => return reg_err(up, copy::BAD_LAUNCH_MODE),
    };
    match up.with_store(|s| s.set_launch_primary(primary)) {
        Ok(()) => reg_ok(up),
        Err(e) => reg_err(up, &e),
    }
}

fn updates_check() -> Value {
    json!({ "supported": false, "reason": "no-updater", "message": copy::UPDATES_UNSUPPORTED,
        "currentVersion": super::vs::client_app_version(),
        "prestageSupported": false, "prestageStatus": "idle" })
}
fn removal_steps(exe: Option<&Path>) -> String {
    let Some(exe) = exe else {
        return copy::REMOVE_UNKNOWN.into();
    };
    let is_app = |p: &&Path| p.extension() == Some(OsStr::new("app"));
    if let Some(app) = exe.ancestors().find(is_app) {
        let name = app.file_name().unwrap_or_default().to_string_lossy();
        let folder = app.parent().unwrap_or(app).to_string_lossy();
        return copy::remove_mac_bundle(&name, &folder);
    }
    let system = ["/usr/bin", "/usr/lib", "/opt", "/nix/store", "/snap"];
    if system.iter().any(|d| exe.starts_with(d)) {
        return copy::REMOVE_WITH_PACKAGE_MANAGER.into();
    }
    copy::remove_app_file(&exe.to_string_lossy())
}
fn uninstall_summary(exe: Option<&Path>) -> Value {
    let home = (!os_denied()).then(wings_platform::hermes_home::resolve_desktop_hermes_home);
    let home = home.flatten().unwrap_or_default();
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    };
    json!({ "agent_installed": home.join("hermes-agent").is_dir(), "gui_installed": true,
        "code_removal_allowed": false, "native_removal_instructions": removal_steps(exe),
        "hermes_home": home, "packaged_app_paths": [], "source_built_artifacts": [],
        "platform": platform, "userdata_dir": "", "userdata_exists": home.is_dir() })
}
fn open_apps_settings() -> Value {
    if !cfg!(windows) || os_denied() {
        return refused(copy::UNINSTALL_EXTERNAL);
    }
    // A fixed address: the page cannot pass one.
    let open = Command::new("explorer.exe")
        .arg("ms-settings:appsfeatures")
        .spawn();
    open.map_or_else(|_| refused(copy::REMOVE_UNKNOWN), |_| json!({ "ok": true }))
}

fn recycle(up: &Up, args: &[Value]) -> Value {
    let url = up.active_connection().map(|c| c.url).unwrap_or_default();
    if !term::is_local_gateway_url(&url) || wings_protocol::ssh_remote::is_ssh(&url) {
        return refused(copy::RESTART_REMOTE);
    }
    if os_denied() {
        return refused(copy::ISOLATED);
    }
    recycle_with(hermes_binary(), args, RESTART_TIMEOUT)
}
fn hermes_binary() -> Option<PathBuf> {
    let on_path = term::resolve_hermes_binary(std::env::var_os("PATH").as_deref());
    // Apps started from the Dock or a launcher get a short PATH.
    on_path.or_else(|| {
        let home = wings_platform::hermes_home::resolve_desktop_hermes_home()?;
        let venv = home.join("hermes-agent").join("venv");
        let dirs = [
            home.parent()?.join(".local").join("bin"),
            venv.join("bin"),
            venv.join("Scripts"),
        ];
        let joined = std::env::join_paths(dirs).ok()?;
        term::resolve_hermes_binary(Some(&joined))
    })
}
fn recycle_with(bin: Option<PathBuf>, args: &[Value], timeout: Duration) -> Value {
    let named = arg_str(args, 0);
    let profile = term::backend_profile_arg(named);
    if named.is_some_and(|n| n != "default") && profile.is_none() {
        return refused(copy::BAD_PROFILE);
    }
    let Some(bin) = bin else {
        return refused(copy::RESTART_NO_HERMES);
    };
    let mut cmd = Command::new(bin);
    cmd.args(["--profile", profile.as_deref().unwrap_or("default")]);
    cmd.args(["gateway", "restart"]);
    match run_bounded(cmd, timeout) {
        Ok(out) if out.code == Some(0) => json!({ "ok": true }),
        Ok(_) => refused(copy::RESTART_FAILED),
        Err(RunError::Timeout) => refused(copy::RESTART_TIMED_OUT),
        Err(RunError::Spawn) => refused(copy::RESTART_NO_HERMES),
    }
}

pub(super) struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RunError {
    Spawn,
    Timeout,
}
/// Runs `cmd` with no input and bounded output, and kills it at `timeout`.
pub(super) fn run_bounded(mut cmd: Command, timeout: Duration) -> Result<Output, RunError> {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let deadline = Instant::now() + timeout;
    let mut child = cmd.spawn().map_err(|_| RunError::Spawn)?;
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Timeout);
            }
        }
    };
    // A background child may still hold the pipes: never wait for it.
    let take =
        |rx: mpsc::Receiver<String>| rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    Ok(Output {
        code,
        stdout: take(out),
        stderr: take(err),
    })
}
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let _ = (&mut pipe).take(MAX_PIPE_BYTES).read_to_end(&mut raw);
            let _ = tx.send(String::from_utf8_lossy(&raw).into_owned());
            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        });
    }
    rx
}

#[cfg(test)]
#[path = "bridge_ops_settings_tests.rs"]
mod tests;
