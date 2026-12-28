//! Finds Hermes on the other machine and attaches to its own gateway, the way
//! Hermes Desktop does: `gateway tickets --probe`, `gateway attach --start`,
//! then one open `gateway tickets --serve` that hands out one-use tickets.

use super::run::Link;
use super::target::Failure;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};
use url::Url;

const MARK: &str = "wings-ssh:";
const PURPOSES: [&str; 4] = [
    "native-http",
    "native-profile-create",
    "native-profile-registry",
    "interactive",
];
const MAX_LINE: usize = 256 * 1024;
const HELLO: Duration = Duration::from_secs(20);
/// Kept for the forward and the ticket command after attaching.
const RESERVE: Duration = Duration::from_secs(35);

/// `$1` is the Hermes path the user set, or empty. Prints marked lines only.
const FIND: &str = r#"m=wings-ssh:
echo "${m}os=$(uname -s)"
root=${HERMES_HOME:-$HOME/.hermes}
case "$root" in */profiles/*) root=${root%/profiles/*} ;; esac
echo "${m}root=$root"
if [ -e "$root/.hermes-update-in-progress" ]; then echo "${m}updating=yes"; fi
h=$1
if [ -n "$h" ]; then
  case "$h" in "~/"*) h="$HOME/${h#??}" ;; esac
  if [ ! -x "$h" ] || [ -d "$h" ]; then echo "${m}error=bad-hermes-path"; exit 0; fi
else
  for c in "$(bash -lc 'command -v hermes' 2>/dev/null | tail -n 1)" "$HOME/.local/bin/hermes" /usr/local/bin/hermes "$HOME/.hermes/hermes-agent/venv/bin/hermes"; do
    case "$c" in /*) if [ -x "$c" ] && [ ! -d "$c" ]; then h=$c; break; fi ;; esac
  done
  if [ -z "$h" ]; then echo "${m}error=hermes-not-found"; exit 0; fi
fi
echo "${m}path=$h"
exit 0"#;

/// Quotes one word for POSIX sh.
pub(super) fn word(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Found {
    /// The Hermes home that owns updates and profiles.
    pub root: String,
    /// Absolute path of the `hermes` command.
    pub hermes: String,
    pub updating: bool,
}

fn absolute(raw: &str) -> Option<String> {
    let ok = raw.starts_with('/') && raw.len() <= 4096 && !raw.chars().any(char::is_control);
    ok.then(|| raw.to_owned())
}

pub(super) async fn find(link: &Link, hermes_path: &str) -> Result<Found, Failure> {
    let script = format!("set -- {}\n{FIND}", word(hermes_path));
    let limit = link.limits().exec * 2;
    let out = link.exec(&script, None, limit).await?;
    let get = |key: &str| {
        let line = out.stdout.lines().find_map(|l| {
            let rest = l.trim_end().strip_prefix(MARK)?;
            rest.strip_prefix(key)?.strip_prefix('=')
        });
        line.unwrap_or("").to_owned()
    };
    if !matches!(get("os").as_str(), "Linux" | "Darwin") {
        return Err(Failure::new("unsupported-platform", ""));
    }
    match get("error").as_str() {
        "bad-hermes-path" => return Err(Failure::new("bad-hermes-path", "")),
        "" => {}
        _ => return Err(Failure::new("hermes-not-found", "")),
    }
    let (Some(root), Some(hermes)) = (absolute(&get("root")), absolute(&get("path"))) else {
        return Err(Failure::new("hermes-not-found", ""));
    };
    let updating = get("updating") == "yes";
    Ok(Found {
        root,
        hermes,
        updating,
    })
}

/// Runs `inner` there and stops it there after `secs`: ending `ssh` alone
/// would leave a hung command running on the other machine.
fn watched(inner: &str, secs: u64) -> String {
    format!(
        "set -m 2>/dev/null; ({inner}) </dev/null & p=$!; set +m 2>/dev/null; \
(sleep {secs} </dev/null >/dev/null 2>&1; kill -9 -- -$p 2>/dev/null; kill -9 $p 2>/dev/null) & w=$!; \
wait $p; r=$?; kill $w 2>/dev/null; wait $w 2>/dev/null; echo \"{MARK}exit=$r\""
    )
}
fn exit_code(stdout: &str) -> Option<i32> {
    let mark = format!("{MARK}exit=");
    let line = stdout
        .lines()
        .rev()
        .find_map(|l| l.trim().split_once(&mark))?;
    line.1.parse().ok()
}
fn last_json(stdout: &str) -> Option<Value> {
    let lines = stdout.lines().rev().map(str::trim);
    lines
        .filter(|l| l.starts_with('{'))
        .find_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(Value::is_object)
}

/// `true`: attach to the gateway there. `false`: a definite answer that this
/// Hermes is too old for it. No answer is an error, never a reason to start a
/// second Hermes beside the first.
pub(super) async fn probe(link: &Link, hermes: &str) -> Result<bool, Failure> {
    let limit = link.limits().probe;
    let inner = format!(
        "{} gateway tickets --probe --json 2>/dev/null",
        word(hermes)
    );
    let script = watched(&inner, limit.as_secs() + 5);
    let mut why = Failure::new("timeout", "");
    for _ in 0..2 {
        let out = match link
            .exec(&script, None, limit + Duration::from_secs(8))
            .await
        {
            Ok(out) => out,
            Err(e) if !e.retryable() => return Err(e),
            Err(e) => {
                why = e;
                continue;
            }
        };
        let usable = last_json(&out.stdout).is_some_and(|v| {
            let has = |p: &str| {
                v["purposes"]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(p)))
            };
            v["protocol"] == 1 && PURPOSES.iter().all(|p| has(p))
        });
        if usable {
            return Ok(true);
        }
        match exit_code(&out.stdout) {
            // Ended by a signal: hung, not an answer.
            Some(code) if code < 128 => return Ok(false),
            _ => why = Failure::new("timeout", ""),
        }
    }
    Err(Failure::new("gateway-probe-indeterminate", &why.detail))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub instance: String,
    /// `host:port` on the other machine's loopback, as `ssh -L` takes it.
    pub remote: String,
}
/// Accepts only a plain loopback address there, as for a gateway here.
pub(super) fn endpoint(v: &Value) -> Option<Endpoint> {
    let url = Url::parse(v["api_origin"].as_str()?).ok()?;
    let host = url.host_str()?;
    let plain = url.scheme() == "http"
        && matches!(host, "127.0.0.1" | "[::1]" | "localhost")
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty());
    let caps = v["capabilities"].as_array()?;
    text("profile_id")?;
    let ok = plain && v["runtime_protocol"] == 1 && caps.contains(&json!("session-authority-v1"));
    ok.then_some(Endpoint {
        instance: text("instance_id")?.to_owned(),
        remote: format!("{host}:{}", url.port()?),
    })
}

/// A profile name that may go on a command line; blank means `default`, which
/// is always named because the command would otherwise follow the active one.
pub(super) fn profile_arg(raw: &str) -> Result<String, Failure> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Ok("default".into());
    }
    let ok = name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    ok.then_some(name)
        .ok_or_else(|| Failure::new("bad-profile", ""))
}

/// `gateway attach --start`: finds the running gateway or starts it.
pub(super) async fn attach(
    link: &Link,
    hermes: &str,
    profile: &str,
    until: Instant,
) -> Result<Endpoint, Failure> {
    let left = until.saturating_duration_since(Instant::now());
    let limit = link.limits().attach.min(left.saturating_sub(RESERVE));
    let limit = limit.max(Duration::from_secs(5));
    let wait = limit.as_secs().saturating_sub(15).max(1);
    let script = format!(
        "{} --profile {profile} gateway attach --start --json --timeout {wait} 2>/dev/null; echo \"{MARK}exit=$?\"",
        word(hermes)
    );
    let out = match link.exec(&script, None, limit).await {
        Ok(out) => out,
        Err(e) if e.kind == "timeout" => return Err(Failure::new("gateway-attach-retry", "")),
        Err(e) => return Err(e),
    };
    let Some(v) = last_json(&out.stdout) else {
        return Err(Failure::new("gateway-attach-retry", ""));
    };
    let state = v["state"].as_str().unwrap_or("");
    let reason = v["reason_code"].as_str().unwrap_or("");
    let open = state == "ready" || (state == "draining" && reason == "restart_wait");
    if exit_code(&out.stdout) == Some(0) && open {
        return endpoint(&v["endpoint"]).ok_or(Failure::new("gateway-attach-protocol", ""));
    }
    let own = v["message"].as_str().unwrap_or("").trim();
    let detail = if own.is_empty() { reason } else { own };
    let again = matches!(state, "starting" | "absent") || reason == "ticket_unavailable";
    let kind = ["gateway-attach-refused", "gateway-attach-retry"][usize::from(again)];
    Err(Failure::new(kind, detail))
}

struct Ask {
    purpose: &'static str,
    profile: Option<String>,
    reply: oneshot::Sender<Result<String, Failure>>,
}
/// Asks the open ticket command for one-use tickets.
#[derive(Clone)]
pub(super) struct Tickets(mpsc::UnboundedSender<Ask>);
impl Tickets {
    pub(super) async fn mint(
        &self,
        purpose: &'static str,
        profile: Option<String>,
    ) -> Result<String, Failure> {
        let gone = || Failure::new("gateway-changed", "");
        let (reply, answer) = oneshot::channel();
        let ask = Ask {
            purpose,
            profile,
            reply,
        };
        self.0.send(ask).map_err(|_| gone())?;
        answer.await.map_err(|_| gone())?
    }
}

struct Talk {
    _child: Child,
    input: ChildStdin,
    output: ChildStdout,
    buf: Vec<u8>,
}
impl Talk {
    /// The next line. Safe to drop half way: what was read stays in `buf`.
    async fn line(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=end).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                return serde_json::from_slice(&line).ok();
            }
            if self.buf.len() > MAX_LINE || self.output.read_buf(&mut self.buf).await.ok()? == 0 {
                return None;
            }
        }
    }
}
async fn start(link: &Link, script: &str, instance: &str) -> Result<Talk, Failure> {
    let mut child = link.talk(script)?;
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(Failure::new("unknown", ""));
    };
    let mut talk = Talk {
        _child: child,
        input,
        output,
        buf: Vec::new(),
    };
    let hello = timeout(HELLO, talk.line()).await;
    let hello = hello.map_err(|_| Failure::new("timeout", ""))?;
    let hello = hello.ok_or(Failure::new("gateway-changed", ""))?;
    let same = hello["type"] == "hello"
        && hello["protocol"] == 1
        && hello["endpoint"]["instance_id"] == instance;
    let own = hello["error"]["message"].as_str().unwrap_or("");
    same.then_some(talk)
        .ok_or_else(|| Failure::new("gateway-changed", own))
}

fn answer(v: &Value) -> Result<String, Failure> {
    let safe = |t: &&str| {
        let ok = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
        !t.is_empty() && t.len() <= 256 && t.bytes().all(ok)
    };
    if let Some(ticket) = v["ticket"].as_str().filter(safe)
        && v["ok"] == true
    {
        return Ok(ticket.to_owned());
    }
    let code = v["error"]["code"].as_str().unwrap_or("");
    let kind = match code {
        "unknown_profile" | "profile_not_served" | "invalid_request" => "gateway-profile-refused",
        _ => "gateway-ticket-refused",
    };
    let own = v["error"]["message"].as_str().unwrap_or(code);
    Err(Failure::new(kind, own))
}

/// Opens the ticket command and checks it speaks for the gateway we attached
/// to. It ends when the last [`Tickets`] is dropped.
pub(super) async fn tickets(
    link: &Arc<Link>,
    hermes: &str,
    profile: &str,
    instance: &str,
) -> Result<Tickets, Failure> {
    let script = format!(
        "exec {} --profile {profile} gateway tickets --serve --json",
        word(hermes)
    );
    let first = start(link, &script, instance).await?;
    let (tx, rx) = mpsc::unbounded_channel();
    let limit = link.limits().ticket;
    let (link, instance) = (Arc::downgrade(link), instance.to_owned());
    tokio::spawn(async move { serve(rx, first, link, script, instance, limit).await });
    Ok(Tickets(tx))
}

async fn serve(
    mut asks: mpsc::UnboundedReceiver<Ask>,
    first: Talk,
    link: std::sync::Weak<Link>,
    script: String,
    instance: String,
    limit: Duration,
) {
    type Waiting = HashMap<u64, (Instant, oneshot::Sender<Result<String, Failure>>)>;
    let (mut talk, mut waiting, mut id) = (Some(first), Waiting::new(), 0u64);
    loop {
        let due = waiting.values().map(|w| w.0).min();
        let idle = Instant::now() + Duration::from_secs(3600);
        let ask = tokio::select! {
            ask = asks.recv() => match ask {
                Some(ask) => ask,
                None => return,
            },
            line = async {
                match talk.as_mut() {
                    Some(t) => t.line().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(v) = line {
                    let hit = v["id"].as_u64().and_then(|id| waiting.remove(&id));
                    if let Some((_, reply)) = hit {
                        let _ = reply.send(answer(&v));
                    }
                } else {
                    // The command ended. The next request opens it again.
                    talk = None;
                    for (_, (_, reply)) in waiting.drain() {
                        let _ = reply.send(Err(Failure::new("gateway-changed", "")));
                    }
                }
                continue;
            }
            () = sleep_until(due.unwrap_or(idle)) => {
                if due.is_some() {
                    talk = None;
                    for (_, (_, reply)) in waiting.drain() {
                        let _ = reply.send(Err(Failure::new("timeout", "")));
                    }
                }
                continue;
            }
        };
        if talk.is_none() {
            let Some(link) = link.upgrade() else { return };
            match start(&link, &script, &instance).await {
                Ok(t) => talk = Some(t),
                Err(e) => {
                    let _ = ask.reply.send(Err(e));
                    continue;
                }
            }
        }
        id += 1;
        let mut body = json!({ "id": id, "purpose": ask.purpose });
        if let Some(profile) = ask.profile {
            body["profile"] = profile.into();
        }
        let sent = match talk.as_mut() {
            Some(t) => t.input.write_all(format!("{body}\n").as_bytes()).await,
            None => continue,
        };
        if sent.is_err() {
            talk = None;
            let _ = ask.reply.send(Err(Failure::new("gateway-changed", "")));
        } else {
            waiting.insert(id, (Instant::now() + limit, ask.reply));
        }
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
