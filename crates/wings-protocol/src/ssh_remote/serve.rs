//! The private `hermes serve` for a machine whose Hermes cannot share its own
//! gateway yet. [`serve.py`](serve.py) runs there and does the work; its text,
//! the session token included, travels over stdin and never as an argument.

use super::attach::Found;
use super::run::Link;
use super::target::Failure;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::time::Duration;

const PROGRAM: &str = include_str!("serve.py");

async fn call(link: &Link, args: &Value, limit: Duration) -> Result<Value, Failure> {
    let data = STANDARD.encode(args.to_string());
    let text = format!("{PROGRAM}main(json.loads(base64.b64decode('{data}')))\n");
    let out = link.exec("exec python3 -", Some(text), limit).await?;
    let line = out.stdout.lines().rev().find(|l| l.starts_with('{'));
    let v = line.and_then(|l| serde_json::from_str::<Value>(l).ok());
    let Some(v) = v else {
        let last = out.stderr.lines().rev().find(|l| !l.trim().is_empty());
        return Err(Failure::new("spawn-failed", last.unwrap_or("")));
    };
    let kind = match v["error"].as_str() {
        None => return Ok(v),
        Some("update-required") => "update-required",
        Some("update-in-progress") => "update-in-progress",
        Some("remote-lockfile-skew") => "remote-lockfile-skew",
        Some("remote-profile-missing") => "remote-profile-missing",
        Some("ready-timeout") => "ready-timeout",
        Some(_) => "spawn-failed",
    };
    Err(Failure::new(kind, v["detail"].as_str().unwrap_or("")))
}

/// Refuses while Hermes is being updated there. Starting it would break both.
pub(super) async fn check_update(link: &Link, at: &Found) -> Result<(), Failure> {
    if !at.updating {
        return Ok(());
    }
    let ask = json!({ "op": "check", "root": at.root });
    match call(link, &ask, link.limits().exec).await {
        Ok(v) if v["updating"] == false => Ok(()),
        Err(e) if !matches!(e.kind, "spawn-failed") => Err(e),
        _ => Err(Failure::new("update-in-progress", "")),
    }
}

/// Starts it, or finds the one this app already owns. Returns its port there.
pub(super) async fn start(
    link: &Link,
    at: &Found,
    profile: &str,
    owner: &str,
    token: &str,
) -> Result<u16, Failure> {
    let ready = link.limits().ready;
    let ask = json!({ "op": "start", "root": at.root, "hermes": at.hermes, "owner": owner,
        "profile": profile, "token": token, "ready": ready.as_secs() });
    let out = call(link, &ask, ready + Duration::from_secs(75)).await?;
    let port = out["port"].as_u64().and_then(|p| u16::try_from(p).ok());
    port.filter(|p| *p > 0)
        .ok_or(Failure::new("spawn-failed", ""))
}

/// Stops it, only when it is provably the one this app started with `token`.
pub(super) async fn stop(link: &Link, owner: &str, token: &str) {
    let ask = json!({ "op": "stop", "owner": owner, "token": token });
    let _ = call(link, &ask, Duration::from_secs(10)).await;
}
