//! Local Hermes runtime discovery, `hermes gateway ensure --json` execution,
//! process lifecycle ownership, and setup-mode persistence.
//!
//! Mirrors `apps/desktop/electron/{main.ts,backend-resolution.ts,source-backend.ts,
//! updater-process.ts,local-gateway.ts,backend-spawn-env.ts}` (baseline `6ecdb1f`).

#[cfg(any(windows, test))]
#[path = "first_run_tickets.rs"]
pub(crate) mod tickets;

use crate::upstream::bridge_ops::themes::{is_real_dir, open_regular_readonly};
use crate::upstream::connection_store;
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wings_platform::hermes_home::{
    HermesHomeEnv, OsHermesHomeEnv, PlatformKind, platform_default_hermes_home,
    resolve_desktop_hermes_home_with,
};
use wings_protocol::local_gateway::{
    EnsureOutcome, clear_local_gateway, parse_gateway_ensure_output,
};

/// Non-secret marker recording that the user chose the local Hermes backend.
pub(crate) const SETUP_MODE_FILE: &str = "wings-setup-mode.json";
const MAX_SETUP_MODE_BYTES: u64 = 1024;
const MAX_STDOUT_BYTES: usize = 64 * 1024;
const MAX_STDERR_BYTES: usize = 4 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Matches `GATEWAY_ENSURE_PROTOCOL_DEADLINE_MS + GATEWAY_ENSURE_CLIENT_GRACE_MS` (60s + 15s).
pub const GATEWAY_ENSURE_TIMEOUT: Duration = Duration::from_secs(75);
const POLL_STEP: Duration = Duration::from_millis(15);

/// Never inherited by the local Hermes: a stray value would load modules from elsewhere
/// (`buildDesktopBackendEnv` in `apps/desktop/electron/backend-env.ts`).
const CLEARED_ENV: [&str; 3] = ["PYTHONPATH", "PYTHONHOME", "HERMES_DESKTOP_DEV_SERVER"];

/// Official Hermes installation documentation URL (`README.md`).
pub const INSTALL_DOCS_URL: &str =
    "https://hermes-agent.nousresearch.com/docs/getting-started/installation";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns `true` when spawning or probing real local Hermes processes is denied
/// (unit/integration tests or `--check-startup`).
pub fn local_process_denied() -> bool {
    cfg!(test)
        || wings_platform::real_web_view_denied()
        || wings_protocol::credentials::os_keychain_denied()
        || wings_webview::guards::real_web_view_denied()
}

/// Returns the manual one-time install command for `platform`.
pub const fn install_command_for(platform: PlatformKind) -> &'static str {
    match platform {
        PlatformKind::Windows => "iex (irm https://hermes-agent.nousresearch.com/install.ps1)",
        PlatformKind::MacOs | PlatformKind::Linux => {
            "curl -fsSL https://hermes-agent.nousresearch.com/install.sh | bash"
        }
    }
}

/// Returns the display platform name passed to `install.unsupportedDesc`.
pub const fn platform_label(platform: PlatformKind) -> &'static str {
    match platform {
        PlatformKind::MacOs => "macOS",
        PlatformKind::Linux => "Linux",
        PlatformKind::Windows => "Windows",
    }
}

/// Specification for a single bounded local process invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessSpec {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub timeout: Duration,
}

/// Captured exit status and bounded output streams from a spawned child.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Handle allowing concurrent termination of an active spawned child.
pub trait ChildKiller: Send + Sync {
    fn kill(&self);
}

/// Blocking wait closure paired with a [`ChildKiller`].
pub type ChildWaiter = Box<dyn FnOnce() -> Result<ProcessOutput, String> + Send>;

/// Injectable process runner so local gateway discovery/startup is testable with
/// a recording fake and never spawns real processes under isolation guards.
pub trait LocalProcessRunner: Send + Sync {
    fn spawn(&self, spec: &ProcessSpec) -> Result<(Arc<dyn ChildKiller>, ChildWaiter), String>;
}

struct OsChildHandle {
    child: Mutex<Option<Child>>,
    killed: AtomicBool,
}

impl ChildKiller for OsChildHandle {
    fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.as_mut()
        {
            let _ = child.kill();
        }
    }
}

/// Production [`LocalProcessRunner`] backed by [`std::process::Command`].
/// Refuses every spawn when [`local_process_denied`] is `true`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OsProcessRunner;

fn read_capped_head(mut pipe: impl Read, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = pipe.by_ref().take((limit + 1) as u64).read_to_end(&mut buf);
    buf
}

fn read_capped_tail(mut pipe: impl Read, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while let Ok(n) = pipe.read(&mut chunk) {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > limit {
            let excess = buf.len() - limit;
            buf.drain(..excess);
        }
    }
    buf
}

impl LocalProcessRunner for OsProcessRunner {
    fn spawn(&self, spec: &ProcessSpec) -> Result<(Arc<dyn ChildKiller>, ChildWaiter), String> {
        if local_process_denied() {
            return Err(
                "Local process execution is disabled while isolation guards are active.".to_owned(),
            );
        }
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        for key in &spec.env_remove {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|_| format!("Could not run {}", spec.command))?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let out_thread = stdout_pipe.and_then(|p| {
            std::thread::Builder::new()
                .name("wings-local-stdout".into())
                .spawn(move || read_capped_head(p, MAX_STDOUT_BYTES))
                .ok()
        });
        let err_thread = stderr_pipe.and_then(|p| {
            std::thread::Builder::new()
                .name("wings-local-stderr".into())
                .spawn(move || read_capped_tail(p, MAX_STDERR_BYTES))
                .ok()
        });
        let handle = Arc::new(OsChildHandle {
            child: Mutex::new(Some(child)),
            killed: AtomicBool::new(false),
        });
        let killer: Arc<dyn ChildKiller> = handle.clone();
        let timeout = spec.timeout;
        let waiter: ChildWaiter = Box::new(move || {
            let deadline = Instant::now() + timeout;
            let mut timed_out = false;
            let code = loop {
                if handle.killed.load(Ordering::SeqCst) {
                    let mut guard = handle.child.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(mut c) = guard.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    break 7;
                }
                let polled = {
                    let mut guard = handle.child.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(Some(status)) => {
                                let _ = guard.take();
                                Some(Ok(status.code().unwrap_or(7)))
                            }
                            Ok(None) => None,
                            Err(_) => {
                                let _ = guard.take();
                                Some(Err("Could not wait for local Hermes process".to_owned()))
                            }
                        },
                        None => Some(Ok(7)),
                    }
                };
                if let Some(res) = polled {
                    break res?;
                }
                if Instant::now() >= deadline {
                    timed_out = true;
                    let mut guard = handle.child.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(mut c) = guard.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    break 7;
                }
                std::thread::sleep(POLL_STEP);
            };
            let stdout_bytes = out_thread.and_then(|t| t.join().ok()).unwrap_or_default();
            let stderr_bytes = err_thread.and_then(|t| t.join().ok()).unwrap_or_default();
            let stdout =
                String::from_utf8_lossy(&stdout_bytes[..stdout_bytes.len().min(MAX_STDOUT_BYTES)])
                    .into_owned();
            let mut stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
            if timed_out {
                if !stderr.trim().is_empty() {
                    stderr.push('\n');
                }
                stderr.push_str("hermes gateway ensure timed out");
            }
            Ok(ProcessOutput {
                code,
                stdout,
                stderr,
                timed_out,
            })
        });
        Ok((killer, waiter))
    }
}

struct ManagerInner {
    next_id: u64,
    active: Vec<(u64, Arc<dyn ChildKiller>)>,
    shutting_down: bool,
}

/// Tracks every spawned local Hermes child process so app quit terminates them
/// cleanly without touching unrelated or detached processes.
pub struct LocalBackendManager {
    runner: Arc<dyn LocalProcessRunner>,
    inner: Mutex<ManagerInner>,
}

impl Default for LocalBackendManager {
    fn default() -> Self {
        Self::new(Arc::new(OsProcessRunner))
    }
}

impl LocalBackendManager {
    pub fn new(runner: Arc<dyn LocalProcessRunner>) -> Self {
        Self {
            runner,
            inner: Mutex::new(ManagerInner {
                next_id: 1,
                active: Vec::new(),
                shutting_down: false,
            }),
        }
    }

    /// Runs `spec` while registering its killer so [`Self::shutdown`] terminates it on quit.
    pub fn run_tracked(&self, spec: &ProcessSpec) -> Result<ProcessOutput, String> {
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                return Err("Application is shutting down.".to_owned());
            }
        }
        let (killer, waiter) = self.runner.spawn(spec)?;
        let id = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                drop(guard);
                killer.kill();
                return Err("Application is shutting down.".to_owned());
            }
            let id = guard.next_id;
            guard.next_id = guard.next_id.wrapping_add(1);
            guard.active.push((id, Arc::clone(&killer)));
            id
        };
        let result = waiter();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.active.retain(|(entry_id, _)| *entry_id != id);
        if guard.shutting_down {
            return Err("Application is shutting down.".to_owned());
        }
        result
    }

    /// Terminates every currently running tracked child and clears the registered
    /// local gateway descriptor.
    pub fn shutdown(&self) {
        let killers: Vec<Arc<dyn ChildKiller>> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutting_down = true;
            guard.active.drain(..).map(|(_, k)| k).collect()
        };
        for killer in killers {
            killer.kill();
        }
        clear_local_gateway();
    }

    /// Returns whether [`Self::shutdown`] has been invoked.
    #[cfg(test)]
    pub(crate) fn is_shutting_down(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shutting_down
    }
}

impl Drop for LocalBackendManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Discovered local Hermes backend command or Python source checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalBackendCandidate {
    Command {
        command: String,
        root: Option<PathBuf>,
    },
    Python {
        python: PathBuf,
        root: PathBuf,
    },
}

impl LocalBackendCandidate {
    /// Builds the `hermes gateway ensure --json` invocation matching Desktop `local-gateway.ts`.
    pub fn ensure_spec(&self, hermes_home: Option<&str>) -> ProcessSpec {
        let mut env = vec![(
            "GATEWAY_ON_ALL_ADAPTERS_DOWN".to_owned(),
            "stay_alive".to_owned(),
        )];
        if let Some(home) = hermes_home.map(str::trim).filter(|h| !h.is_empty()) {
            env.push(("HERMES_HOME".to_owned(), home.to_owned()));
        }
        let env_remove = CLEARED_ENV.map(str::to_owned).to_vec();
        match self {
            Self::Command { command, root } => ProcessSpec {
                command: command.clone(),
                args: vec![
                    "gateway".to_owned(),
                    "ensure".to_owned(),
                    "--json".to_owned(),
                ],
                cwd: root.clone(),
                env,
                env_remove,
                timeout: GATEWAY_ENSURE_TIMEOUT,
            },
            Self::Python { python, root } => {
                env.push(("PYTHONPATH".to_owned(), root.to_string_lossy().into_owned()));
                ProcessSpec {
                    command: python.to_string_lossy().into_owned(),
                    args: vec![
                        "-m".to_owned(),
                        "hermes_cli.main".to_owned(),
                        "gateway".to_owned(),
                        "ensure".to_owned(),
                        "--json".to_owned(),
                    ],
                    cwd: Some(root.clone()),
                    env,
                    env_remove,
                    timeout: GATEWAY_ENSURE_TIMEOUT,
                }
            }
        }
    }
}

/// Result of detecting whether a local Hermes runtime is installed on this computer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalInstallState {
    None {
        active_root: String,
    },
    Installed {
        active_root: String,
        backend: LocalBackendCandidate,
    },
}

impl Default for LocalInstallState {
    fn default() -> Self {
        Self::None {
            active_root: String::new(),
        }
    }
}

impl LocalInstallState {
    pub fn active_root(&self) -> &str {
        match self {
            Self::None { active_root } | Self::Installed { active_root, .. } => active_root,
        }
    }

    pub fn is_installed(&self) -> bool {
        matches!(self, Self::Installed { .. })
    }
}

fn join_p(base: &str, child: &str, platform: PlatformKind) -> String {
    let sep = if platform.is_windows() { '\\' } else { '/' };
    format!("{}{sep}{child}", base.trim_end_matches(['/', '\\']))
}

fn looks_like_desktop_binary(cmd: &str) -> bool {
    let lower = cmd.replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or("");
    matches!(
        base,
        "hermes-wings" | "hermes-wings.exe" | "hermes desktop" | "hermes desktop.exe"
    )
}

fn find_source_candidate(
    root: &str,
    platform: PlatformKind,
    is_file: &dyn Fn(&str) -> bool,
) -> Option<LocalBackendCandidate> {
    let entry = join_p(&join_p(root, "hermes_cli", platform), "main.py", platform);
    if !is_file(&entry) {
        return None;
    }
    let staged_names: &[&str] = if platform.is_windows() {
        &["hermes.exe", "hermes.cmd"]
    } else {
        &["hermes"]
    };
    let staged_dir = join_p(&join_p(root, ".hermes", platform), "bin", platform);
    for name in staged_names {
        let p = join_p(&staged_dir, name, platform);
        if is_file(&p) {
            return Some(LocalBackendCandidate::Command {
                command: p,
                root: Some(PathBuf::from(root)),
            });
        }
    }
    let pm_dir = join_p(root, "pm", platform);
    if !is_file(&pm_dir) {
        let venv_bin = if platform.is_windows() {
            join_p(&join_p(root, "venv", platform), "Scripts", platform)
        } else {
            join_p(&join_p(root, "venv", platform), "bin", platform)
        };
        let legacy = join_p(
            &venv_bin,
            if platform.is_windows() {
                "hermes.exe"
            } else {
                "hermes"
            },
            platform,
        );
        if is_file(&legacy) {
            return Some(LocalBackendCandidate::Command {
                command: legacy,
                root: Some(PathBuf::from(root)),
            });
        }
        let py_names: &[&str] = if platform.is_windows() {
            &["python.exe"]
        } else {
            &["python3", "python"]
        };
        for py in py_names {
            let p = join_p(&venv_bin, py, platform);
            if is_file(&p) {
                return Some(LocalBackendCandidate::Python {
                    python: PathBuf::from(p),
                    root: PathBuf::from(root),
                });
            }
        }
    }
    None
}

fn user_bin_launchers(
    env: &dyn HermesHomeEnv,
    platform: PlatformKind,
    hermes_home: Option<&str>,
) -> Vec<String> {
    let mut dirs = Vec::new();
    let home = env.home_dir().unwrap_or_default();
    let default_home = if !home.is_empty() {
        Some(platform_default_hermes_home(
            &home,
            env.var("LOCALAPPDATA").as_deref(),
            env.var("HERMES_DATA_DIR_SUFFIX").as_deref(),
            platform,
        ))
    } else {
        None
    };
    if platform.is_windows() {
        if let Some(h) = hermes_home.or(default_home.as_deref()) {
            dirs.push(join_p(h, "bin", platform));
        }
        if let Some(d) = default_home.as_deref() {
            let candidate = join_p(d, "bin", platform);
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    } else {
        if !home.is_empty() {
            dirs.push(join_p(&join_p(&home, ".local", platform), "bin", platform));
        }
        if let Some(h) = hermes_home.or(default_home.as_deref()) {
            let candidate = join_p(h, "bin", platform);
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    let names: &[&str] = if platform.is_windows() {
        &["hermes.exe", "hermes.cmd"]
    } else {
        &["hermes"]
    };
    let mut out = Vec::new();
    for dir in dirs {
        for name in names {
            out.push(join_p(&dir, name, platform));
        }
    }
    out
}

/// Detects an installed local Hermes runtime using injected env, filesystem, and
/// process runner (mirroring Desktop's `resolveHermesBackend` rungs 1, 3, 4, 5).
pub fn detect_local_backend_with(
    env: &dyn HermesHomeEnv,
    platform: PlatformKind,
    runner: &dyn LocalProcessRunner,
    is_file: &dyn Fn(&str) -> bool,
) -> Result<(LocalInstallState, Option<String>), String> {
    let hermes_home = resolve_desktop_hermes_home_with(env, platform);
    let active_root = hermes_home
        .as_deref()
        .map(|h| join_p(h, "hermes-agent", platform))
        .unwrap_or_default();

    // Rung 1: HERMES_DESKTOP_HERMES_ROOT override.
    if let Some(override_root) = env
        .var("HERMES_DESKTOP_HERMES_ROOT")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        && let Some(backend) = find_source_candidate(&override_root, platform, is_file)
    {
        return Ok((
            LocalInstallState::Installed {
                active_root: override_root,
                backend,
            },
            hermes_home,
        ));
    }

    // Rung 3: HERMES_DESKTOP_HERMES explicit CLI override.
    if let Some(cli) = env
        .var("HERMES_DESKTOP_HERMES")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !looks_like_desktop_binary(s))
        && is_file(&cli)
    {
        return Ok((
            LocalInstallState::Installed {
                active_root,
                backend: LocalBackendCandidate::Command {
                    command: cli,
                    root: None,
                },
            },
            hermes_home,
        ));
    }

    let ignore_existing = env.var("HERMES_DESKTOP_IGNORE_EXISTING").as_deref() == Some("1");
    if !ignore_existing {
        // Rung 4: ACTIVE_HERMES_ROOT (~/.hermes/hermes-agent or %LOCALAPPDATA%\hermes\hermes-agent).
        if !active_root.is_empty()
            && let Some(backend) = find_source_candidate(&active_root, platform, is_file)
        {
            return Ok((
                LocalInstallState::Installed {
                    active_root,
                    backend,
                },
                hermes_home,
            ));
        }

        // Rung 5: Published user-bin launchers. A timeout refuses instead of reporting absent.
        let mut timed_out_launcher: Option<String> = None;
        for launcher in user_bin_launchers(env, platform, hermes_home.as_deref()) {
            if !is_file(&launcher) {
                continue;
            }
            let spec = ProcessSpec {
                command: launcher.clone(),
                args: vec!["--version".to_owned()],
                cwd: None,
                env: Vec::new(),
                env_remove: CLEARED_ENV.map(str::to_owned).to_vec(),
                timeout: PROBE_TIMEOUT,
            };
            match runner.spawn(&spec).and_then(|(_, wait)| wait()) {
                Ok(out) if out.code == 0 => {
                    return Ok((
                        LocalInstallState::Installed {
                            active_root,
                            backend: LocalBackendCandidate::Command {
                                command: launcher,
                                root: None,
                            },
                        },
                        hermes_home,
                    ));
                }
                Ok(out) if out.timed_out => {
                    timed_out_launcher.get_or_insert(launcher);
                }
                _ => {}
            }
        }
        if let Some(launcher) = timed_out_launcher {
            return Err(format!(
                "Hermes at {launcher} did not answer in time. Retry the gateway connection."
            ));
        }
    }

    Ok((LocalInstallState::None { active_root }, hermes_home))
}

/// Detects the installed local Hermes runtime on the live host (returns `None`
/// immediately when [`local_process_denied`] is `true`).
pub fn detect_local_backend_live() -> Result<(LocalInstallState, Option<String>), String> {
    if local_process_denied() {
        return Ok((LocalInstallState::default(), None));
    }
    let is_file = |p: &str| Path::new(p).is_file();
    detect_local_backend_with(
        &OsHermesHomeEnv,
        PlatformKind::current(),
        &OsProcessRunner,
        &is_file,
    )
}

/// Runs `hermes gateway ensure --json` via `manager` and parses/validates its endpoint.
pub fn ensure_local_gateway_blocking(
    manager: &LocalBackendManager,
    candidate: &LocalBackendCandidate,
    hermes_home: Option<&str>,
) -> Result<EnsureOutcome, String> {
    let spec = candidate.ensure_spec(hermes_home);
    let out = manager.run_tracked(&spec)?;
    let outcome = parse_gateway_ensure_output(out.code, &out.stdout, &out.stderr)?;
    #[cfg(windows)]
    wings_protocol::local_gateway::use_ticket_runtime(tickets::ticket_runtime(manager, candidate)?);
    #[cfg(unix)]
    let outcome = {
        let mut owned = outcome;
        owned.endpoint.expected_uid = Some(wings_platform::single_instance::effective_uid());
        owned
    };
    Ok(outcome)
}

/// Returns `true` when `path` is a regular file containing `{"mode":"local"}`.
pub(crate) fn load_local_mode_from(path: &Path) -> bool {
    if !path.parent().is_some_and(is_real_dir) {
        return false;
    }
    let Ok((file, len)) = open_regular_readonly(path) else {
        return false;
    };
    if len > MAX_SETUP_MODE_BYTES {
        return false;
    }
    let mut buf = Vec::new();
    if file
        .take(MAX_SETUP_MODE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_SETUP_MODE_BYTES
    {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<Value>(&buf) else {
        return false;
    };
    val.get("mode").and_then(Value::as_str) == Some("local")
}

/// Writes `{"mode":"local"}` atomically with mode `0600` to `path`.
pub(crate) fn save_local_mode_to(path: &Path) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(&json!({ "mode": "local" }))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    connection_store::atomic_write_0600(path, &body)
}

/// Removes the regular setup-mode marker at `path` if present (never follows symlinks).
pub(crate) fn clear_local_mode_at(path: &Path) {
    if path.parent().is_some_and(is_real_dir)
        && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
    {
        let _ = fs::remove_file(path);
    }
}
