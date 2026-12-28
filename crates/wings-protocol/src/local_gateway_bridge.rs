//! One-use tickets on Windows, minted by the installed Hermes.
//!
//! The control pipe's owner has to be checked before anything is sent to it, and Hermes already
//! does that. One hidden Python process serves every request; identity goes in over its input, so
//! nothing shows up in a command line. Mirrors `apps/desktop/electron/local-gateway-python.ts`.

use super::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

/// The helper answers one request at a time and gives the gateway 5 seconds for each.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const FAILED: &str = "Gateway ticket bootstrap failed";
const SCRIPT: &str = r"
import json, sys
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
with redirect_stdout(sys.stderr):
    from hermes_cli.gateway_client import _session_ticket
    from hermes_cli.gateway_runtime_discovery import DiscoveryError
while True:
    line = sys.stdin.buffer.readline(65537)
    if not line or len(line) > 65536 or not line.endswith(b'\n'):
        break
    request = json.loads(line)
    try:
        with redirect_stdout(sys.stderr):
            endpoint = SimpleNamespace(**request['endpoint'])
            home = Path(endpoint.profile_id)
            if str(home.resolve()) != endpoint.profile_id:
                raise ValueError('invalid ticket endpoint')
            ticket = _session_ticket(home, endpoint, purpose=request['purpose'],
                                     scope='host' if request['purpose'] == 'interactive' else None)
        reply = {'id': request['id'], 'ticket': ticket}
    except DiscoveryError as exc:
        reply = {'id': request['id'], 'error': exc.reason}
    except Exception:
        reply = {'id': request['id'], 'error': 'ticket_failed'}
    print(json.dumps(reply), flush=True)
";

type Reply = Result<String, String>;
/// Requests without an answer yet. `None` once the helper is gone.
type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Reply>>>>>;

struct Helper {
    child: Child,
    stdin: ChildStdin,
    waiting: Waiting,
    sent: u64,
}

#[derive(Default)]
struct State {
    runtime: Option<TicketRuntime>,
    helper: Option<Helper>,
}

static STATE: Mutex<State> = Mutex::new(State {
    runtime: None,
    helper: None,
});

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Names the Hermes that mints tickets from now on.
pub fn use_ticket_runtime(runtime: TicketRuntime) {
    let mut state = lock(&STATE);
    if state.runtime.as_ref() != Some(&runtime) {
        state.helper = None;
        state.runtime = Some(runtime);
    }
}

/// Ends the helper. The next request starts another one.
pub(super) fn close() {
    lock(&STATE).helper = None;
}

fn parse(line: &[u8]) -> Option<(u64, Reply)> {
    let reply: Value = serde_json::from_slice(line).ok()?;
    let ticket = reply.get("ticket").and_then(Value::as_str);
    let result = match ticket.filter(|t| is_safe_ticket(t)) {
        Some(ticket) => Ok(ticket.to_owned()),
        None => Err(match reply.get("error").and_then(Value::as_str) {
            Some("ticket_binding_rejected") => "The gateway does not serve this profile".to_owned(),
            _ => FAILED.to_owned(),
        }),
    };
    Some((reply.get("id")?.as_u64()?, result))
}

fn read_replies(out: impl Read, waiting: &Waiting) {
    let mut out = BufReader::new(out);
    loop {
        let mut line = Vec::new();
        let limit = MAX_TICKET_RESPONSE_BYTES as u64;
        let read = out.by_ref().take(limit).read_until(b'\n', &mut line);
        let Some((id, reply)) = read.ok().and_then(|_| parse(&line)) else {
            break;
        };
        // An answer nobody waits for any more is dropped.
        let waiter = lock(waiting).as_mut().and_then(|w| w.remove(&id));
        if let Some(waiter) = waiter {
            let _ = waiter.send(reply);
        }
    }
    // Every request still waiting ends at once.
    *lock(waiting) = None;
}

impl Helper {
    fn start(runtime: &TicketRuntime) -> Result<Self, String> {
        let mut cmd = Command::new(&runtime.python);
        cmd.args(["-P", "-u", "-c", SCRIPT])
            .current_dir(&runtime.root)
            .env_remove("PYTHONHOME")
            .env("PYTHONPATH", &runtime.root)
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|_| FAILED.to_owned())?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (stdin, stdout) = pipes.ok_or_else(|| FAILED.to_owned())?;
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let helper = Self {
            child,
            stdin,
            waiting: Arc::clone(&waiting),
            sent: 0,
        };
        std::thread::Builder::new()
            .name("wings-local-tickets".into())
            .spawn(move || read_replies(stdout, &waiting))
            .map_err(|_| FAILED.to_owned())?;
        Ok(helper)
    }

    fn send(&mut self, mut request: Value) -> Option<Receiver<Reply>> {
        self.sent += 1;
        request["id"] = self.sent.into();
        let (tx, rx) = channel();
        lock(&self.waiting).as_mut()?.insert(self.sent, tx);
        let line = format!("{request}\n");
        self.stdin.write_all(line.as_bytes()).ok()?;
        Some(rx)
    }
}

pub(super) fn mint(
    endpoint: &LocalGatewayEndpoint,
    purpose: TicketPurpose,
    routed_profile: Option<&str>,
) -> Reply {
    assert_local_gateway_endpoint(endpoint)?;
    let (home, control_home) = routed_profile_home(endpoint, routed_profile)?;
    let request = serde_json::json!({
        "endpoint": {
            "profile_id": home,
            "instance_id": endpoint.instance_id,
            "runtime_protocol": endpoint.runtime_protocol,
            "control_home": control_home,
        },
        "purpose": purpose.as_str(),
    });
    let mut state = lock(&STATE);
    let runtime = state.runtime.clone().ok_or_else(|| FAILED.to_owned())?;
    let running = state.helper.as_mut();
    let reply = match running.and_then(|h| h.send(request.clone())) {
        Some(reply) => reply,
        // Not started yet, or it ended since the last request.
        None => {
            state.helper = None;
            let mut helper = Helper::start(&runtime)?;
            let reply = helper.send(request).ok_or_else(|| FAILED.to_owned())?;
            state.helper = Some(helper);
            reply
        }
    };
    drop(state);
    reply
        .recv_timeout(REPLY_TIMEOUT)
        .unwrap_or_else(|_| Err(FAILED.to_owned()))
}

#[cfg(test)]
#[path = "local_gateway_bridge_tests.rs"]
mod tests;
