//! One authenticated `ssh` connection: run a command, keep one open, forward a
//! loopback port, and end it all. macOS and Linux share one login through a
//! control socket; Windows `ssh` cannot, so each run logs in by itself.

use super::leftovers::{ask, control_dir};
use super::target::{Failure, SshTarget, base_options, classify, quote};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const MAX_OUTPUT: u64 = 1024 * 1024;
/// An idle shared login outlives a crashed Wings by this long, unless the next
/// launch ends it sooner. Twice [`super::KEEP_ALIVE`].
const PERSIST_SECS: u32 = 120;
const FORWARD_ATTEMPTS: usize = 3;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub connect: Duration,
    pub exec: Duration,
    pub forward: Duration,
    pub probe: Duration,
    pub attach: Duration,
    pub ticket: Duration,
    pub health: Duration,
    pub ready: Duration,
    pub total: Duration,
    /// How long a passed check stays good. Several sockets dial at once after
    /// a reconnect; one check serves them all.
    pub fresh: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        let s = Duration::from_secs;
        Self {
            connect: s(15),
            exec: s(20),
            forward: s(15),
            probe: s(75),
            attach: s(90),
            ticket: s(15),
            health: s(10),
            ready: s(120),
            total: s(120),
            fresh: s(5),
        }
    }
}

pub(crate) struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

pub(crate) struct Link {
    ssh: PathBuf,
    target: SshTarget,
    /// Private folder holding the control socket; `None` on Windows.
    control: Option<PathBuf>,
    /// Tells the next launch that this login is in use.
    _in_use: Option<File>,
    limits: Limits,
    tunnels: Mutex<Vec<Child>>,
    opened: AtomicBool,
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> String {
    let mut buf = Vec::new();
    if let Some(p) = pipe {
        let _ = p.take(MAX_OUTPUT).read_to_end(&mut buf).await;
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn command(ssh: &Path, args: &[String]) -> Command {
    let mut cmd = Command::new(ssh);
    cmd.args(args).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // No console window.
    cmd
}
fn spawn_failure(e: &std::io::Error) -> Failure {
    if e.kind() == std::io::ErrorKind::NotFound {
        Failure::new("no-client", "")
    } else {
        Failure::new("unknown", &e.to_string())
    }
}
/// A run that did not succeed, in Hermes Desktop's words for it.
fn failed(out: &Output) -> Failure {
    if out.code.is_none() && out.stderr.trim().is_empty() {
        return Failure::new("unknown", "ssh was stopped");
    }
    Failure::new(classify(&out.stderr), &out.stderr)
}

impl Link {
    pub(crate) fn new(
        ssh: PathBuf,
        target: SshTarget,
        shared: bool,
        limits: Limits,
    ) -> Result<Self, Failure> {
        let made = shared.then(control_dir).transpose();
        let made = made.map_err(|e| Failure::new("unknown", &e.to_string()))?;
        let (control, _in_use) = made.unzip();
        Ok(Self {
            ssh,
            target,
            control,
            _in_use,
            limits,
            tunnels: Mutex::default(),
            opened: AtomicBool::new(false),
        })
    }
    pub(crate) fn limits(&self) -> &Limits {
        &self.limits
    }
    fn options(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(dir) = &self.control {
            for opt in [
                format!("ControlPath={}", dir.join("c").display()),
                "ControlMaster=auto".into(),
                format!("ControlPersist={PERSIST_SECS}"),
            ] {
                args.extend(["-o".to_owned(), opt]);
            }
        }
        args.extend(base_options(self.limits.connect.as_secs()));
        args
    }
    fn control_args(&self, op: &str, forward: Option<&str>) -> Vec<String> {
        let mut args = vec!["-O".to_owned(), op.to_owned()];
        if let Some(spec) = forward {
            args.extend(["-L".to_owned(), spec.to_owned()]);
        }
        args.extend(self.options());
        args.extend(self.target.destination());
        args
    }
    /// `script` is POSIX sh; the login shell on the other side may not be.
    fn exec_args(&self, script: &str) -> Vec<String> {
        let mut args = self.options();
        // Port forwards in the user's own config must not fail this run.
        args.extend(["-o".into(), "ClearAllForwardings=yes".into(), "-T".into()]);
        args.extend(self.target.destination());
        args.push(format!("sh -c {}", quote(script)));
        args
    }
    async fn run(
        &self,
        args: Vec<String>,
        stdin: Option<String>,
        limit: Duration,
    ) -> Result<Output, Failure> {
        let mut cmd = command(&self.ssh, &args);
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| spawn_failure(&e))?;
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let input = child.stdin.take();
        let feed = async move {
            if let (Some(mut pipe), Some(text)) = (input, stdin) {
                let _ = pipe.write_all(text.as_bytes()).await;
            }
        };
        let work = async {
            let read = async { tokio::join!(read_all(out), read_all(err)) };
            tokio::pin!(read);
            let wait = async { tokio::join!(feed, child.wait()).1 };
            let (status, texts) = tokio::select! {
                t = &mut read => (None, Some(t)),
                s = wait => (Some(s), None),
            };
            let texts = match texts {
                Some(t) => t,
                // A background login can keep the pipes open after the exit.
                None => timeout(Duration::from_millis(500), read)
                    .await
                    .unwrap_or_default(),
            };
            let status = match status {
                Some(s) => s,
                None => child.wait().await,
            };
            (status, texts)
        };
        match timeout(limit, work).await {
            Err(_) => Err(Failure::new("timeout", "")),
            Ok((status, (stdout, stderr))) => Ok(Output {
                code: status.ok().as_ref().and_then(ExitStatus::code),
                stdout,
                stderr,
            }),
        }
    }

    /// Logs in, or explains why not.
    pub(crate) async fn open(&self) -> Result<(), Failure> {
        // A little longer than ssh's own limit, so its reason arrives first.
        let limit = self.limits.connect + Duration::from_secs(5);
        let args = if self.control.is_some() {
            let mut args: Vec<String> = ["-M", "-N", "-f", "-o", "ClearAllForwardings=yes"]
                .map(str::to_owned)
                .into();
            args.extend(self.options());
            args.extend(self.target.destination());
            args
        } else {
            self.exec_args("exit 0")
        };
        self.opened.store(true, Ordering::Release);
        let out = self.run(args, None, limit).await?;
        if out.code == Some(0) {
            Ok(())
        } else {
            Err(failed(&out))
        }
    }
    /// A login can answer checks after sleep while its channels hang, so this
    /// also runs a real command.
    pub(crate) async fn alive(&self) -> bool {
        if self.control.is_none() {
            return false;
        }
        let ok = |r: Result<Output, Failure>| r.is_ok_and(|o| o.code == Some(0));
        ok(self
            .run(self.control_args("check", None), None, self.limits.health)
            .await)
            && ok(self
                .run(self.exec_args("exit 0"), None, self.limits.health)
                .await)
    }
    /// Keeps the shared login from idling out while a forward is in use.
    pub(crate) async fn touch(&self) {
        if self.control.is_some() {
            let _ = self
                .run(self.control_args("check", None), None, self.limits.exec)
                .await;
        }
    }
    /// Runs a script there. Only a lost connection (255) is an error.
    pub(crate) async fn exec(
        &self,
        script: &str,
        stdin: Option<String>,
        limit: Duration,
    ) -> Result<Output, Failure> {
        let out = self.run(self.exec_args(script), stdin, limit).await?;
        if matches!(out.code, None | Some(255)) {
            return Err(failed(&out));
        }
        Ok(out)
    }
    /// Starts a command that stays open and talks in lines.
    pub(crate) fn talk(&self, script: &str) -> Result<Child, Failure> {
        let mut cmd = command(&self.ssh, &self.exec_args(script));
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        // Not kept: only the exit matters, and it must never fill up.
        cmd.stderr(Stdio::null());
        cmd.spawn().map_err(|e| spawn_failure(&e))
    }

    /// Forwards a free loopback port here to `remote` (`host:port`) there.
    pub(crate) async fn forward(&self, remote: &str) -> Result<u16, Failure> {
        for _ in 0..FORWARD_ATTEMPTS {
            let port = std::net::TcpListener::bind(("127.0.0.1", 0))
                .and_then(|l| l.local_addr())
                .map_err(|e| Failure::new("port-in-use", &e.to_string()))?
                .port();
            let spec = format!("127.0.0.1:{port}:{remote}");
            let refused = if self.control.is_some() {
                let args = self.control_args("forward", Some(&spec));
                let out = self.run(args, None, self.limits.forward).await?;
                if out.code == Some(0) {
                    return Ok(port);
                }
                out.stderr
            } else {
                match self.tunnel(&spec, port).await? {
                    Ok(child) => {
                        self.tunnels
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(child);
                        return Ok(port);
                    }
                    Err(stderr) => stderr,
                }
            };
            let t = refused.to_ascii_lowercase();
            let taken = [
                "address already in use",
                "cannot listen to port",
                "forwarding request failed",
                "port forwarding failed",
            ];
            if !taken.iter().any(|s| t.contains(s)) {
                return Err(Failure::new(classify(&refused), &refused));
            }
        }
        Err(Failure::new("port-in-use", ""))
    }
    /// One `ssh -N -L` per forward, ready once it reports that it listens.
    async fn tunnel(&self, spec: &str, port: u16) -> Result<Result<Child, String>, Failure> {
        let mut args = self.options();
        args.extend(["-o", "ExitOnForwardFailure=yes", "-v", "-N", "-L", spec].map(str::to_owned));
        args.extend(self.target.destination());
        let mut cmd = command(&self.ssh, &args);
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        cmd.stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| spawn_failure(&e))?;
        let Some(pipe) = child.stderr.take() else {
            return Err(Failure::new("unknown", ""));
        };
        let mut lines = BufReader::new(pipe).lines();
        let mut seen = String::new();
        let ready = async {
            while let Ok(Some(line)) = lines.next_line().await {
                if line.contains("Local forwarding listening on")
                    && line.trim_end().ends_with(&format!("port {port}."))
                {
                    return true;
                }
                if !line.starts_with("debug") && seen.len() < 4096 {
                    seen.push_str(&line);
                    seen.push('\n');
                }
            }
            false
        };
        match timeout(self.limits.forward, ready).await {
            Err(_) => Err(Failure::new("timeout", "")),
            Ok(false) => Ok(Err(seen)),
            Ok(true) => {
                tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
                Ok(Ok(child))
            }
        }
    }
    pub(crate) async fn unforward(&self, port: u16, remote: &str) {
        if self.control.is_some() {
            let spec = format!("127.0.0.1:{port}:{remote}");
            let args = self.control_args("cancel", Some(&spec));
            let _ = self.run(args, None, self.limits.health).await;
        }
    }
}

/// Ends the shared login, its forwards and every run on it. The remote gateway
/// is not touched. Blocking, but it only talks to a local socket.
impl Drop for Link {
    fn drop(&mut self) {
        let tunnels = self.tunnels.get_mut().unwrap_or_else(|e| e.into_inner());
        for child in tunnels.iter_mut() {
            let _ = child.start_kill();
        }
        let Some(dir) = self.control.clone() else {
            return;
        };
        if self.opened.load(Ordering::Acquire) && dir.join("c").exists() {
            let mut cmd = std::process::Command::new(&self.ssh);
            cmd.args(self.control_args("exit", None));
            ask(cmd);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Runs `work` every `every` until it says stop.
pub(crate) async fn repeat<F: Future<Output = bool>>(every: Duration, work: impl Fn() -> F) {
    loop {
        sleep(every).await;
        if !work().await {
            return;
        }
    }
}
