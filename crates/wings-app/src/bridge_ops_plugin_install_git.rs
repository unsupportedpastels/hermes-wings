//! Private hardened Git subprocess and repository-fetch helpers for [`super`]
//! (`bridge_ops_plugin_install`).

use super::*;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind::NotFound, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

const MAX_GIT_OUTPUT_BYTES: u64 = 64 * 1024;
const GIT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const GIT_KILL_WAIT: Duration = Duration::from_millis(500);

fn os_denied() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn read_bounded_pipe(pipe: Option<impl Read>) -> String {
    let mut buf = Vec::new();
    if let Some(reader) = pipe {
        let _ = reader.take(MAX_GIT_OUTPUT_BYTES).read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(unix)]
fn kill_process_tree(pid: u32) {
    if pid <= 1 || i32::try_from(pid).is_err() {
        return;
    }
    let pgid = format!("-{pid}");
    let bin = if Path::new("/bin/kill").is_file() {
        "/bin/kill"
    } else {
        "kill"
    };
    let ok = Command::new(bin)
        .args(["-9", "--", &pgid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    // On BSD/macOS `/bin/kill` rejects `--` after `-9`; Linux procps-ng requires `--`
    // because `-PID` alone is parsed as an option and silently skips signaling.
    if !ok && cfg!(not(target_os = "linux")) {
        let _ = Command::new(bin)
            .args(["-9", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(windows)]
fn kill_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    if pid == 0 {
        return;
    }
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(WINDOWS_CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(unix, windows)))]
fn kill_process_tree(_pid: u32) {}

fn wait_bounded(child: &mut Child, limit: Duration) {
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= end => return,
            Ok(None) => thread::sleep(GIT_POLL_INTERVAL),
        }
    }
}

fn terminate_child_tree(child: &mut Child) {
    let pid = child.id();
    if pid > 0 {
        kill_process_tree(pid);
    }
    let _ = child.kill();
    wait_bounded(child, GIT_KILL_WAIT);
}

fn validate_fetch_inputs(spec: &PluginRepoSpec, pin: Option<&str>) -> Result<(), FetchError> {
    let url = spec.git_url.as_str();
    let is_https = url
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"));
    if !is_https || url.chars().any(char::is_whitespace) || url.contains('#') {
        return Err(FetchError::Failed(
            "Repository URL must be a plain https:// URL.".into(),
        ));
    }
    let parsed = parse_and_validate_repo_spec(url).map_err(FetchError::Failed)?;
    if parsed.owner != spec.owner
        || parsed.repo != spec.repo
        || parsed.git_ref.is_some()
        || parsed.subpath.is_some()
    {
        return Err(FetchError::Failed(
            "Repository specification fields do not match git_url.".into(),
        ));
    }
    if let Some(r) = spec.git_ref.as_deref() {
        validate_git_ref(r).map_err(FetchError::Failed)?;
    }
    if let Some(s) = spec.subpath.as_deref() {
        validate_subpath(s).map_err(FetchError::Failed)?;
    }
    if let Some(p) = pin
        && !is_commit_sha(&p.to_ascii_lowercase())
    {
        return Err(FetchError::Failed(
            "A pinned revision must be a full 40-character commit SHA.".into(),
        ));
    }
    Ok(())
}

pub(super) fn fetch_commit_args(target: &str) -> [&str; 5] {
    ["fetch", "--depth=1", "origin", "--", target]
}

/// Resolves `git` (or `git.exe`) from `PATH` without spawning a subprocess.
pub fn resolve_git_binary() -> Option<PathBuf> {
    if os_denied() {
        return None;
    }
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|cand| fs::metadata(cand).is_ok_and(|m| m.is_file()))
}

impl GitRepoFetcher {
    /// Builds a hardened `git` command for `args` with optional working directory.
    pub fn build_command<I, S>(&self, args: I, cwd: Option<&Path>) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = Command::new(&self.git_bin);
        cmd.envs(git_hardened_env());
        for (k, v) in git_hardened_config_pairs() {
            cmd.arg("-c").arg(format!("{k}={v}"));
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        }
        cmd
    }

    pub(super) fn run(&self, args: &[&str], cwd: Option<&Path>) -> Result<String, FetchError> {
        let sub = args.first().copied().unwrap_or("command");
        let map_spawn = |e: io::Error| {
            if e.kind() == NotFound {
                FetchError::Unavailable("git is not available".into())
            } else {
                FetchError::Failed(format!("failed to spawn git: {e}"))
            }
        };
        let mut child = self.build_command(args, cwd).spawn().map_err(map_spawn)?;
        let (out_p, err_p) = (child.stdout.take(), child.stderr.take());
        let (out_t, err_t) = (
            thread::spawn(|| read_bounded_pipe(out_p)),
            thread::spawn(|| read_bounded_pipe(err_p)),
        );
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() >= deadline => {
                    terminate_child_tree(&mut child);
                    drop((out_t, err_t));
                    let secs = self.timeout.as_secs();
                    return Err(FetchError::Failed(format!(
                        "Git {sub} timed out after {secs}s."
                    )));
                }
                Ok(None) => thread::sleep(GIT_POLL_INTERVAL),
                Err(e) => {
                    terminate_child_tree(&mut child);
                    drop((out_t, err_t));
                    return Err(FetchError::Failed(format!("git wait failed: {e}")));
                }
            }
        };
        let (out, err) = (
            out_t.join().unwrap_or_default(),
            err_t.join().unwrap_or_default(),
        );
        if status.success() {
            Ok(out)
        } else {
            Err(FetchError::Failed(format!(
                "Git {sub} failed: {}",
                err.trim()
            )))
        }
    }

    fn rev_parse(&self, cwd: &Path, rev: &str) -> Result<String, FetchError> {
        if rev.starts_with('-') {
            return Err(FetchError::Failed("invalid revision.".into()));
        }
        let sha = self
            .run(
                &["rev-parse", "--verify", "--end-of-options", rev],
                Some(cwd),
            )?
            .trim()
            .to_ascii_lowercase();
        is_commit_sha(&sha)
            .then_some(sha)
            .ok_or_else(|| FetchError::Failed("invalid SHA.".into()))
    }
}

impl RepoFetcher for GitRepoFetcher {
    fn fetch_repo(
        &self,
        spec: &PluginRepoSpec,
        pin: Option<&str>,
        dest: &Path,
    ) -> Result<FetchedRepo, FetchError> {
        validate_fetch_inputs(spec, pin)?;
        if os_denied() {
            return Err(FetchError::Unavailable(
                "Git plugin fetches are disabled while OS integration is denied.".into(),
            ));
        }
        let ds = dest
            .to_str()
            .ok_or_else(|| FetchError::Failed("destination path is not valid UTF-8".into()))?;
        let is_sha = |r: &str| is_commit_sha(&r.to_ascii_lowercase());
        let mut args = vec!["clone", "--depth=1"];
        if spec.subpath.is_some() {
            args.extend(["--filter=blob:none", "--no-checkout"]);
        }
        if pin.is_none()
            && let Some(r) = spec.git_ref.as_deref()
            && !is_sha(r)
        {
            args.extend(["--branch", r]);
        }
        args.extend(["--", &spec.git_url, ds]);
        self.run(&args, None)?;

        if let Some(sub) = &spec.subpath {
            self.run(&["config", "core.sparseCheckout", "true"], Some(dest))?;
            let esc = sub
                .trim_matches('/')
                .replace('\\', "\\\\")
                .replace('*', "\\*")
                .replace('?', "\\?")
                .replace('[', "\\[");
            let info = dest.join(".git").join("info");
            fs::create_dir_all(&info)
                .and_then(|()| fs::write(info.join("sparse-checkout"), format!("/{esc}/\n")))
                .map_err(|e| FetchError::Failed(format!("sparse-checkout write failed: {e}")))?;
            if pin.is_none() {
                self.run(&["checkout", "HEAD"], Some(dest))?;
            }
        }

        let eff = pin.or_else(|| spec.git_ref.as_deref().filter(|r| is_sha(r)));
        let Some(raw_pin) = eff else {
            return Ok(FetchedRepo {
                head_sha: self.rev_parse(dest, "HEAD")?,
            });
        };
        let target = raw_pin.to_ascii_lowercase();
        if !is_commit_sha(&target) {
            return Err(FetchError::Failed(
                "A pinned revision must be a full 40-character commit SHA.".into(),
            ));
        }
        let to_moved = |e| match e {
            FetchError::Unavailable(m) => FetchError::Unavailable(m),
            FetchError::CommitUnavailable(m) | FetchError::Failed(m) => {
                FetchError::CommitUnavailable(m)
            }
        };
        if self.rev_parse(dest, "HEAD").ok().as_deref() != Some(target.as_str()) {
            self.run(&fetch_commit_args(&target), Some(dest))
                .map_err(to_moved)?;
            // `git checkout --detach` rejects `--` and `--end-of-options` before the commit;
            // `is_commit_sha(&target)` guarantees 40 lowercase hex chars (cannot start with `-`).
            self.run(&["checkout", "--detach", &target], Some(dest))
                .map_err(to_moved)?;
        } else if spec.subpath.is_some() {
            self.run(&["checkout", "HEAD"], Some(dest))
                .map_err(to_moved)?;
        }
        let head = self.rev_parse(dest, "HEAD").map_err(to_moved)?;
        let peeled = self
            .rev_parse(dest, &format!("{target}^{{commit}}"))
            .map_err(to_moved)?;
        if head != peeled {
            return Err(FetchError::CommitUnavailable(format!(
                "HEAD is not {target}."
            )));
        }
        Ok(FetchedRepo { head_sha: head })
    }
}

#[cfg(test)]
#[path = "bridge_ops_plugin_install_hardening_tests.rs"]
mod hardening_tests;
