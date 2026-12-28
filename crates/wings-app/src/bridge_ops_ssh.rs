//! The SSH connection test: one non-interactive `ssh` run that finds Hermes on
//! the remote host. It starts nothing there and never asks for a password.
//!
//! `ssh` is started directly, never through a local shell. Host and user names
//! are checked against a strict character set, because `~/.ssh/config` rules may
//! hand them to one.

use super::settings::{RunError, run_bounded};
use super::{ConnectionExtras, obj_str, os_denied};
use crate::runtime::sanitize_error_message;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use wings_i18n::host_bridge as copy;
use wings_protocol::ssh_remote::{SshTarget, base_options, classify, quote};

const CONNECT: Duration = Duration::from_secs(15);
/// For finding Hermes once connected.
const PROBE_TIME: Duration = Duration::from_secs(30);
const MARK: &str = "wings-ssh-test:";
/// `$1` is the Hermes path the user set, or empty. Prints marked lines only.
const PROBE: &str = r#"m=wings-ssh-test:
echo "${m}os=$(uname -s)"
echo "${m}arch=$(uname -m)"
h=$1
if [ -n "$h" ]; then
  case "$h" in "~/"*) h="$HOME/${h#??}" ;; esac
  if [ ! -x "$h" ] || [ -d "$h" ]; then echo "${m}error=bad-path"; exit 0; fi
else
  for c in "$(bash -lc 'command -v hermes' 2>/dev/null | tail -n 1)" "$HOME/.local/bin/hermes" /usr/local/bin/hermes "$HOME/.hermes/hermes-agent/venv/bin/hermes"; do
    if [ -x "$c" ] && [ ! -d "$c" ]; then h=$c; break; fi
  done
  if [ -z "$h" ]; then echo "${m}error=missing"; exit 0; fi
fi
t=
if command -v timeout >/dev/null 2>&1; then t="timeout 15"; fi
echo "${m}path=$h"
echo "${m}version=$($t "$h" --version 2>&1 | head -n 1)"
help=$($t "$h" serve --help 2>&1)
case "$help" in *ssh-session-token-file*) case "$help" in *ssh-owner-nonce*) echo "${m}support=yes" ;; esac ;; esac
exit 0"#;

/// Reads the page's form. A pasted `ssh user@host:port` is understood.
fn from_form(o: &Map<String, Value>) -> Result<SshTarget, &'static str> {
    let port = o.get("sshPort").filter(|v| !v.is_null()).map(|v| {
        let text = v.as_str().and_then(|s| s.trim().parse().ok());
        v.as_u64().or(text).unwrap_or(0)
    });
    let field = |k| obj_str(o, k).unwrap_or("");
    let (key, path) = (field("sshKeyPath"), field("sshRemoteHermesPath"));
    SshTarget::new(field("sshHost"), field("sshUser"), port, key, path)
}
fn args(target: &SshTarget, connect: Duration) -> Vec<String> {
    let mut args = base_options(connect.as_secs());
    args.extend(["-o", "ClearAllForwardings=yes", "-T"].map(str::to_owned));
    args.extend(target.destination());
    let path = quote(&target.hermes_path);
    args.push(format!("sh -c {} sh {path}", quote(PROBE)));
    args
}
fn failed(kind: &str, msg: &str) -> Value {
    json!({ "ok": false, "reachable": false, "baseUrl": "", "version": null, "sshError": kind,
        "error": sanitize_error_message(msg, &[]) })
}

/// Tests the values typed in the connection form.
pub(super) fn test_form(obj: &Map<String, Value>) -> Value {
    run(from_form(obj))
}
/// Tests a saved SSH machine.
pub(super) fn test_saved(host: &str, ext: &ConnectionExtras) -> Value {
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    let (key, path) = (text(&ext.ssh_key_path), text(&ext.ssh_remote_hermes_path));
    let port = ext.ssh_port.map(u64::from);
    run(SshTarget::new(
        host,
        &text(&ext.ssh_user),
        port,
        &key,
        &path,
    ))
}
fn run(target: Result<SshTarget, &'static str>) -> Value {
    let target = match target {
        Ok(t) => t,
        Err(kind) => return failed("unreachable", &copy::ssh_failure(kind, "", "", "")),
    };
    if os_denied() {
        return failed("unknown", copy::ISOLATED);
    }
    let set = crate::ssh_machine::settings();
    match set.ssh {
        Ok(ssh) => run_with(&ssh, &target, set.connect.unwrap_or(CONNECT), PROBE_TIME),
        Err(kind) => failed("unknown", &copy::ssh_failure(kind, "", "", "")),
    }
}
fn run_with(ssh: &Path, target: &SshTarget, connect: Duration, probe: Duration) -> Value {
    let who = target.display();
    let once = || {
        let mut cmd = Command::new(ssh);
        cmd.args(args(target, connect));
        run_bounded(cmd, connect + probe)
    };
    // A timeout is not a verdict: try once more, as Hermes Desktop does.
    let out = match once() {
        Err(RunError::Timeout) => once(),
        first => first,
    };
    let out = match out {
        Ok(out) => out,
        Err(RunError::Spawn) => return failed("unknown", copy::SSH_NO_CLIENT),
        Err(RunError::Timeout) => {
            return failed("timeout", &copy::ssh_failure("timeout", &who, "", ""));
        }
    };
    let get = |key: &str| {
        let line = out.stdout.lines().find_map(|l| {
            let rest = l.trim_end().strip_prefix(MARK)?;
            rest.strip_prefix(key)?.strip_prefix('=')
        });
        line.unwrap_or("").to_owned()
    };
    let os = get("os");
    if os.is_empty() && out.code == Some(255) {
        let detail: String = out.stderr.trim().chars().take(600).collect();
        let kind = classify(&out.stderr);
        return failed(
            kind,
            &copy::ssh_failure(kind, &who, &target.known_host(), &detail),
        );
    }
    if !matches!(os.as_str(), "Linux" | "Darwin") {
        return failed("unsupported-platform", copy::SSH_UNSUPPORTED);
    }
    match get("error").as_str() {
        "bad-path" => return failed("hermes-not-found", copy::SSH_BAD_HERMES_PATH),
        "missing" => return failed("hermes-not-found", copy::SSH_NO_HERMES),
        _ => {}
    }
    if get("support") != "yes" {
        return failed("update-required", copy::SSH_UPDATE_REQUIRED);
    }
    let version = get("version");
    json!({ "ok": true, "reachable": true, "baseUrl": "", "version": version, "sshError": null,
        "error": null, "remotePlatform": format!("{os}/{}", get("arch")),
        "remoteHermesPath": get("path"), "remoteHermesVersion": version, "host": who })
}

#[cfg(test)]
#[path = "bridge_ops_ssh_tests.rs"]
mod tests;
