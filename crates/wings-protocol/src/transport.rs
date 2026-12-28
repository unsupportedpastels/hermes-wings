//! One task owns the socket, pending calls and server requests of a single dial.
//! A replacement never inherits work from the old gateway, including unresolved prompts.
use crate::api::{Command, Connection, Event, Rx, Tx};
#[cfg(test)]
use futures_util::{SinkExt, StreamExt};
use send_queue::SocketIo;
#[cfg(test)]
use send_queue::send_message;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::{sync::mpsc, time::Duration};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Error, Message},
};
mod connection;
mod failure;
mod handshake;
pub(crate) mod later;
mod liveness;
mod send_queue;
pub(crate) use connection::dial as dial_socket;
use connection::dial;
pub use failure::{
    GatewayFailureKind, REASON_RUNTIME_DRAINING, gateway_failure_kind, is_runtime_draining_error,
    is_transient_stop_failure, rpc_error_reason, split_group_refusal, strip_runtime_draining,
    strip_submit_refusal,
};
use failure::{push_submit_refusal, socket_error, transient_io};
use later::Pending;
use liveness::{Heartbeat, LivenessProbe, WorkingSessions};

const MAX_QUESTIONS: usize = 1024;
const MAX_PENDING_RPCS: usize = 1_024;
const MAX_QUESTION_ID_BYTES: usize = 256;
const DIAL: Duration = Duration::from_secs(20);
const HANDSHAKE: Duration = Duration::from_secs(30);
pub(crate) const RPC_TIMED_OUT: &str = "Gateway request timed out; outcome unknown";
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
const WS_PONG_TIMEOUT: Duration = Duration::from_secs(50);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Commands = UnboundedReceiver<Command>;
type Wire<T> = Result<T, &'static str>;

const ABRUPT: &str = "Gateway connection ended without a close frame";
const RESET: &str = "Gateway connection reset by peer";
const INTERRUPTED: &str = "Gateway network connection interrupted";
const UNREACHABLE: &str = "Cannot reach the gateway; check the address and port";
const UNAVAILABLE: &str = "The gateway is temporarily unavailable. Try reconnecting shortly.";
const RUNTIME_DRAINING: &str = "The gateway is draining. Try reconnecting shortly.";
const DIAL_TIMEOUT: &str = "Gateway connection timed out";
const INIT_TIMEOUT: &str = "Timed out initializing the gateway";
const WRITE_TIMEOUT: &str = "Gateway write timed out";
const HEARTBEAT_TIMEOUT: &str = "Gateway stopped responding";
const INVALID_UTF8: &str = "Invalid gateway UTF-8";

/// Only transport-owned, transient disconnects. Never classify arbitrary RPC
/// messages, close reasons, or a deliberate disconnect as a request to redial.
pub fn retryable_disconnect(reason: &str) -> bool {
    matches!(
        reason,
        ABRUPT
            | RESET
            | INTERRUPTED
            | UNREACHABLE
            | UNAVAILABLE
            | RUNTIME_DRAINING
            | DIAL_TIMEOUT
            | INIT_TIMEOUT
            | WRITE_TIMEOUT
            | HEARTBEAT_TIMEOUT
            | "Cannot reach gateway for sign-in"
            | crate::local_gateway::LOCAL_TICKET_FAILED
            | "Gateway address lookup or connection failed"
            | "Gateway socket I/O error"
            | "Gateway WebSocket handshake failed"
            | "Too many connections. Wait a moment, then reconnect."
            | "Gateway closed the connection"
            | "Gateway closed the connection (code 1000)"
            | "Gateway closed the connection (code 1001)"
            | "Gateway closed the connection (code 1006)"
            | "Gateway closed the connection (code 1011)"
            | "Gateway closed the connection (code 1012)"
            | "Gateway closed the connection (code 1013)"
            | "Gateway closed the connection (code 1014)"
            | "Gateway closed the connection (code 4408)"
            | "Gateway closed the connection (code 4513)"
            | "Gateway closed the connection (code 4514)"
    ) || crate::ssh_remote::retryable(reason)
        || crate::net_proxy::retryable(reason)
}

#[derive(Clone)]
struct Ui {
    slot: u64,
    events: mpsc::Sender<Event>,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl Ui {
    fn emit(&self, event: Event) {
        let event = if self.slot == 0 {
            event
        } else {
            Event::Agent {
                slot: self.slot,
                event: Box::new(event),
            }
        };
        if self.events.send(event).is_ok() {
            (self.wake)();
        }
    }
    fn fail(&self, id: u64, message: &str) {
        self.emit(Event::Result {
            id,
            result: Err(message.into()),
        });
    }
}

/// Notify the consumer after enqueueing a message. Rendering, toolkit choice and
/// repaint coalescing belong to the subscriber, never the protocol client.
pub fn start(wake: impl Fn() + Send + Sync + 'static) -> (Tx, Rx) {
    let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let (events, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ui = Ui {
            events,
            slot: 0,
            wake: std::sync::Arc::new(wake),
        };
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(multiplex(commands, ui)),
            Err(_) => ui.emit(Event::Disconnected(
                "Could not start network runtime".into(),
            )),
        }
    });
    (tx, rx)
}

// A call issued without a usable socket belongs to no future connection. In particular,
// never queue a prompt, capability declaration or reply across an account switch.
async fn control(commands: &mut Commands, ui: &Ui) -> Option<Connection> {
    loop {
        match commands.recv().await {
            Some(Command::Connect(c)) => return Some(c),
            Some(Command::Disconnect) | None => return None,
            Some(Command::Rpc { id, .. }) => ui.fail(id, "Not connected; request not sent"),
            _ => (),
        }
    }
}

// Canonical live frames and reverse requests may carry only a session_id.
// One socket per used profile keeps even identical IDs unambiguous. All use
// the same runtime, origin and OAuth account, each with a fresh ticket.
async fn multiplex(mut commands: Commands, ui: Ui) {
    let (root, rx) = tokio::sync::mpsc::unbounded_channel();
    let primary = run(rx, &ui);
    let dispatch = async {
        while let Some(cmd) = commands.recv().await {
            match cmd {
                Command::Fork { slot, commands } if slot != 0 => {
                    let child = Ui { slot, ..ui.clone() };
                    tokio::spawn(async move {
                        run(commands, &child).await;
                    });
                }
                cmd => {
                    if root.send(cmd).is_err() {
                        break;
                    }
                }
            }
        }
        drop(root);
    };
    tokio::join!(primary, dispatch);
}

async fn run(mut commands: Commands, ui: &Ui) {
    let mut next = None;
    let mut refused = false;
    loop {
        let mut c = match next.take() {
            Some(c) => c,
            None => match control(&mut commands, ui).await {
                Some(c) => c,
                None if commands.is_closed() && commands.is_empty() => return,
                None => continue,
            },
        };
        ui.emit(Event::Connecting("Connecting to Hermes gateway".into()));
        let profile = std::mem::take(&mut c.profile);
        let connected = tokio::select! {
            new = control(&mut commands, ui) => {
                next = new;
                Err("Disconnected".to_owned())
            },
            result = async {
                crate::ssh_remote::ready(&c.url).await?;
                timeout(DIAL, dial(c)).await.unwrap_or(Err(DIAL_TIMEOUT)).map_err(str::to_owned)
            } => result,
        };
        let reason = match connected {
            Err(reason) => reason,
            Ok(mut socket) => {
                let mut session = Session::new(ui, profile);
                session.early.off = std::mem::take(&mut refused);
                let reason = match session.drive(&mut socket, &mut commands).await {
                    Ok(new) => {
                        next = new;
                        "Disconnected".to_owned()
                    }
                    Err(reason) => reason,
                };
                refused = session.refused_early();
                for id in session.never_sent().chain(session.pending.keys().copied()) {
                    ui.fail(id, "Disconnected before reply; outcome unknown");
                }
                let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
                reason
            }
        };
        ui.emit(Event::Disconnected(reason));
    }
}

#[derive(PartialEq)]
enum Phase {
    ReadyFrame,
    Hello,
    Capabilities,
    Open,
}
struct Session<'a> {
    ui: &'a Ui,
    profile: String,
    phase: Phase,
    heartbeat: Option<Heartbeat>,
    probe: LivenessProbe,
    working: WorkingSessions,
    pending: HashMap<u64, Pending>,
    next_deadline: Option<Instant>,
    questions: HashSet<Value>,
    early: handshake::Early,
    later: later::Later,
    outbound: send_queue::Outbound,
}

impl<'a> Session<'a> {
    fn new(ui: &'a Ui, profile: String) -> Self {
        Self {
            ui,
            profile,
            phase: Phase::ReadyFrame,
            heartbeat: None,
            probe: Default::default(),
            working: Default::default(),
            pending: HashMap::new(),
            next_deadline: None,
            questions: HashSet::new(),
            early: Default::default(),
            later: Default::default(),
            outbound: Default::default(),
        }
    }

    fn is_working(&self) -> bool {
        self.working.any() || self.pending.values().any(|p| p.prompt_submit || p.upload)
    }

    fn expire_pending(&mut self, now: Instant) -> bool {
        if self.next_deadline.is_none_or(|d| now < d) {
            return false;
        }
        let mut earliest: Option<Instant> = None;
        let mut expired = false;
        self.pending.retain(|id, until| {
            if until.deadline > now {
                earliest = Some(earliest.map_or(until.deadline, |d| d.min(until.deadline)));
                return true;
            }
            if self.outbound.buffered(*id) {
                // The final flush re-arms this ID. Never fail a pending
                // action and then send it after reporting the timeout.
                return true;
            }
            self.ui.fail(*id, RPC_TIMED_OUT);
            expired = true;
            false
        });
        self.next_deadline = earliest;
        expired
    }

    async fn drive(
        &mut self,
        socket: &mut Socket,
        commands: &mut Commands,
    ) -> Result<Option<Connection>, String> {
        self.drive_with_ws_timeouts(socket, commands, WS_PING_INTERVAL, WS_PONG_TIMEOUT)
            .await
    }

    #[cfg(test)]
    async fn drive_with_ws_ping(
        &mut self,
        socket: &mut Socket,
        commands: &mut Commands,
        ws_ping_interval: Duration,
    ) -> Result<Option<Connection>, String> {
        self.drive_with_ws_timeouts(socket, commands, ws_ping_interval, WS_PONG_TIMEOUT)
            .await
    }

    async fn drive_with_ws_timeouts(
        &mut self,
        socket: &mut Socket,
        commands: &mut Commands,
        ws_ping_interval: Duration,
        ws_pong_timeout: Duration,
    ) -> Result<Option<Connection>, String> {
        let deadline = Instant::now() + HANDSHAKE;
        let mut ws_ping = interval_at(Instant::now() + ws_ping_interval, ws_ping_interval);
        ws_ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut ws_pong_deadline: Option<Instant> = None;
        loop {
            let now = Instant::now();
            if self.phase != Phase::Open && now >= deadline {
                return Err(INIT_TIMEOUT.into());
            }
            if self.heartbeat.is_none() && ws_pong_deadline.is_some_and(|d| now >= d) {
                return Err(HEARTBEAT_TIMEOUT.into());
            }
            if self.outbound.stall_deadline().is_some_and(|d| now >= d) {
                return Err(WRITE_TIMEOUT.into());
            }
            if let Some(frame) = self.probe.on_timer(now, self.is_working())? {
                self.outbound.push_frame(frame);
            }
            let has_pending = !self.pending.is_empty();
            if !self.outbound.is_mid_fragment()
                && let Some(h) = self.heartbeat.as_mut()
            {
                if now >= h.next {
                    let stall = has_pending && h.should_stall_probe(now);
                    self.outbound.push_frame(h.tick(now)?);
                    if stall {
                        self.probe.arm_stall(now);
                    }
                } else {
                    h.check_silence(now)?;
                }
            }
            if self.expire_pending(now)
                && self
                    .heartbeat
                    .as_ref()
                    .is_some_and(|h| h.should_stall_probe(now))
                && let Some(frame) = self.probe.start_stall(now)
            {
                self.outbound.push_frame(frame);
            }
            while let Some(frame) = self.next_later() {
                self.outbound.push_frame(frame);
            }
            // poll_flush can go Pending without waking us. Include the stall
            // deadline in this select, not only after the next socket event.
            if self.outbound.has_work() {
                self.outbound.arm_stall();
            }
            let hb_next = self
                .outbound
                .next_heartbeat(self.heartbeat.as_ref().map(Heartbeat::next_wake));
            let wake = self
                .next_deadline
                .into_iter()
                .chain((self.phase != Phase::Open).then_some(deadline))
                .chain(hb_next)
                .chain(self.probe.next_wake())
                .chain(ws_pong_deadline.filter(|_| self.heartbeat.is_none()))
                .chain(self.outbound.stall_deadline())
                .min();
            tokio::select! {
                _ = sleep_until(wake.unwrap_or(now)), if wake.is_some() => (),
                _ = ws_ping.tick(), if self.phase == Phase::Open => {
                    if self.heartbeat.is_none()
                        && ws_pong_deadline.is_some_and(|d| Instant::now() >= d)
                    {
                        continue;
                    }
                    self.outbound.push_control(Message::Ping(Default::default()));
                    if self.heartbeat.is_none() {
                        ws_pong_deadline.get_or_insert(Instant::now() + ws_pong_timeout);
                    }
                }
                cmd = commands.recv() => match cmd {
                    Some(Command::Connect(c)) => return Ok(Some(c)),
                    Some(Command::Disconnect) | None => return Ok(None),
                    Some(Command::ProbeLiveness) => {
                        if self.phase == Phase::Open
                            && !self.outbound.is_mid_fragment()
                            && let Some(ping) = self.probe.start_wake(Instant::now())
                        {
                            self.outbound.push_frame(ping);
                        }
                    }
                    Some(cmd) => if let Some(cmd) = self.hold_back(cmd).and_then(|c| self.put_off(c))
                        && let Some(frame) = self.outgoing(cmd)
                    {
                        self.outbound.push_frame(frame);
                    },
                },
                io = self.outbound.drive_io(socket) => {
                    let msg = match io? {
                        SocketIo::Wrote => {
                            self.outbound.refresh_finished_deadlines(&mut self.pending, &mut self.next_deadline);
                            // A JSON ping cannot pass a fragment. Defer the silence
                            // window until FIN; write stalls still have a hard limit.
                            if self.outbound.wrote_fragment() {
                                self.outbound.mark_upload(&self.pending);
                                self.probe.on_inbound();
                                if let Some(h) = &mut self.heartbeat {
                                    h.fragment_flushed(Instant::now());
                                }
                            }
                            continue;
                        }
                        SocketIo::Read(msg) => msg,
                    };
                    // WebSocket control traffic is not a gateway.ping answer.
                    // Tungstenite queues a pong and flushes it on the next read.
                    let text = match msg {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Binary(bytes))) => bytes.try_into().map_err(|_| INVALID_UTF8)?,
                        Some(Ok(Message::Pong(bytes))) if self.outbound.upload_progress(&bytes, &self.pending) => {
                            ws_pong_deadline = None;
                            self.probe.on_inbound();
                            if let Some(h) = &mut self.heartbeat {
                                h.fragment_flushed(Instant::now());
                            }
                            continue;
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => {
                            ws_pong_deadline = None;
                            continue;
                        }
                        Some(Ok(Message::Close(Some(frame)))) => {
                            return Err(format!("Gateway closed the connection (code {})", u16::from(frame.code)));
                        }
                        Some(Ok(Message::Close(None))) | None => return Err("Gateway closed the connection".into()),
                        Some(Ok(Message::Frame(_))) => return Err("Unexpected raw WebSocket frame".into()),
                        Some(Err(error)) => return Err(socket_error(error).into()),
                    };
                    ws_pong_deadline = None;
                    let frame = serde_json::from_str(&text).map_err(|_| "Invalid gateway JSON")?;
                    drop(text);
                    let reply = self.incoming(frame)?;
                    self.probe.on_inbound();
                    if let Some(h) = &mut self.heartbeat {
                        h.received(Instant::now());
                    }
                    if let Some(reply) = reply {
                        self.outbound.push_frame(reply);
                    }
                    for cmd in self.released() {
                        if let Some(frame) = self.put_off(cmd).and_then(|c| self.outgoing(c)) {
                            self.outbound.push_frame(frame);
                        }
                    }
                }
            }
        }
    }

    fn outgoing(&mut self, cmd: Command) -> Option<Value> {
        match cmd {
            Command::Reply { id, mut result } => {
                let frame = match &mut result {
                    _ if !self.questions.remove(&id) => None,
                    Ok(answer) => {
                        let mut frame = json!({"jsonrpc":"2.0","id":id,"result":null});
                        // Moved, not serialized: `json!` would leave a second copy behind.
                        frame["result"] = answer.take();
                        Some(frame)
                    }
                    Err(message) => {
                        let ended = message == crate::api::SESSION_INTERRUPTED;
                        let plain = if ended { -32603 } else { -32601 };
                        let (code, message) = crate::api::split_reply_error(message)
                            .unwrap_or((plain, message.as_str()));
                        Some(
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
                        )
                    }
                };
                result.iter_mut().for_each(crate::secret::wipe_value);
                frame
            }
            Command::Rpc {
                id,
                method,
                mut params,
            } => {
                if !self.takes_calls() {
                    self.ui.fail(id, "Not connected; request not sent");
                    return None;
                }
                if self.pending.contains_key(&id) {
                    self.ui.fail(id, "Duplicate pending request ID");
                    return None;
                }
                if self.pending.len() >= MAX_PENDING_RPCS {
                    self.ui
                        .fail(id, "Too many pending gateway requests; request not sent");
                    return None;
                }
                // A host-wide list returns room authorities on served sibling
                // profiles. Client::group_rpc validates the active roster; keep
                // the explicit owner only on these bound room operations.
                let room_owner = matches!(
                    method.as_str(),
                    "groups.capabilities"
                        | "groups.state"
                        | "groups.log"
                        | "groups.send"
                        | "groups.disband"
                        | "groups.attachment.upload"
                        | "groups.attachment.download"
                        | "groups.members.update"
                ) && params["profile"]
                    .as_str()
                    .is_some_and(|p| !p.trim().is_empty())
                    && (method == "groups.capabilities"
                        || params["room_id"].as_str().is_some_and(|r| !r.is_empty()));
                if !room_owner && !self.scope(&method, &mut params) {
                    self.ui
                        .fail(id, "Request profile does not match the connection");
                    return None;
                }
                let deadline = Instant::now() + liveness::rpc_timeout(&method, &params);
                self.pending.insert(
                    id,
                    Pending {
                        deadline,
                        inbox_list: method == "inbox.list",
                        prompt_submit: method == "prompt.submit",
                        upload: liveness::is_upload_rpc(&method),
                        first: later::is_first(&method),
                        send: crate::core::queue::reply_wire::is_send(&method),
                        correction: matches!(method.as_str(), "session.steer" | "session.redirect"),
                        group_refusal: failure::says_group_refusal(&method),
                        restores_questions: matches!(
                            method.as_str(),
                            "session.resume" | "session.events.since"
                        ),
                    },
                );
                self.next_deadline = Some(self.next_deadline.map_or(deadline, |d| d.min(deadline)));
                Some(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            }
            Command::Notify { method, mut params } if self.phase == Phase::Open => self
                .scope(&method, &mut params)
                .then(|| json!({"jsonrpc":"2.0","method":method,"params":params})),
            _ => None,
        }
    }

    // Profile is an RPC parameter on a host-scoped socket, not a URL selector.
    // Keep transport-level methods (notably client.capabilities) free of extra keys.
    fn scope(&self, method: &str, params: &mut Value) -> bool {
        if self.profile.is_empty() {
            return true;
        }
        if params
            .get("profile")
            .is_some_and(|p| !p.is_null() && p != &self.profile)
        {
            return false;
        }
        if method.starts_with("session.")
            || method.starts_with("prompt.")
            || method.starts_with("config.")
            || matches!(
                method,
                "approval.respond"
                    | "clarify.respond"
                    | "clarify.lock"
                    | "file.attach"
                    | "image.attach_bytes"
                    | "image.detach"
                    | "media.attach_bytes"
                    | "commands.catalog"
                    | "command.dispatch"
                    | "slash.exec"
                    | "complete.slash"
                    | "complete.path"
            )
        {
            if params.is_null() {
                *params = json!({});
            }
            if !params.is_object() {
                return false;
            }
            params["profile"] = json!(self.profile);
        }
        true
    }

    fn question(&mut self, id: Value, method: String, params: Value) {
        if self.phase != Phase::Open {
            return;
        }
        let valid_id = id.is_number()
            || id
                .as_str()
                .is_some_and(|s| s.len() <= MAX_QUESTION_ID_BYTES);
        if valid_id && self.questions.len() < MAX_QUESTIONS && self.questions.insert(id.clone()) {
            self.ui.emit(Event::Request { id, method, params });
        }
    }

    fn incoming(&mut self, mut frame: Value) -> Wire<Option<Value>> {
        if frame["jsonrpc"] != "2.0" {
            return Err("Not a Hermes JSON-RPC connection");
        }
        let method = frame.get("method");
        let result = frame.get("result").is_some();
        let error = !frame["error"].is_null();
        let id = &frame["id"];
        if !(id.is_null() || id.is_string() || id.is_number())
            || method.is_some_and(|m| !m.is_string() || result || error)
            || (method.is_none() && (result == error || (result && frame.get("id").is_none())))
            || (error && !frame["error"]["code"].is_i64())
        {
            return Err("Invalid gateway JSON-RPC envelope");
        }
        let id = frame["id"].take();
        if let Some(method) = frame["method"].as_str().map(str::to_owned) {
            if !id.is_null() {
                if self.phase == Phase::Open {
                    self.question(id, method, frame["params"].take());
                }
                return Ok(None);
            }
            let params = frame["params"].take();
            // Only our validated handshake can publish this local UI event.
            if method == "native.capabilities" {
                return Ok(None);
            }
            let mut handshake = None;
            if method == "event" {
                if params["type"] == "gateway.ready" && self.phase == Phase::ReadyFrame {
                    let payload = &params["payload"];
                    if payload["session_authority"] != true {
                        return Err("This endpoint is not a canonical Hermes gateway");
                    }
                    self.heartbeat =
                        (payload["heartbeat"] == true).then(|| Heartbeat::new(Instant::now()));
                    handshake = Some(self.negotiate(payload["resumed_handshake"] == true));
                } else if params["type"] == "request.cancel" {
                    self.questions.remove(&params["payload"]["id"]);
                } else {
                    self.working.observe_event(&params);
                }
            }
            self.ui.emit(Event::Notification { method, params });
            if self.phase == Phase::Hello && handshake.is_some() {
                self.announce();
            }
            return Ok(handshake);
        }
        if (self.phase == Phase::Hello && id == "native.hello")
            || (self.phase == Phase::Capabilities && id == "native.capabilities")
        {
            let fold = self.phase == Phase::Hello;
            if fold && frame["error"]["code"] == -32601 {
                return Ok(Some(self.negotiate(false)));
            }
            if !frame["error"].is_null() {
                if frame["error"]["data"]["reason"] == "runtime_draining" {
                    return Err(RUNTIME_DRAINING);
                }
                return Err("Gateway rejected the client handshake");
            }
            let mut result = frame["result"].take();
            let params = if fold {
                result
                    .get_mut("capabilities_result")
                    .map(Value::take)
                    .ok_or("Invalid client.hello response")?
            } else {
                result
            };
            if !params.is_object() {
                return Err("Gateway rejected the client handshake");
            }
            self.phase = Phase::Open;
            self.announce();
            self.ui.emit(Event::Notification {
                method: "native.capabilities".into(),
                params,
            });
        } else if let Some(id) = id.as_u64() {
            let Some(pending) = self.pending.remove(&id) else {
                return Ok(None);
            };
            if self.pending.is_empty() {
                self.next_deadline = None;
            }
            let result = if let Some(err) = frame.get("error").filter(|e| !e.is_null()) {
                let message = err["message"].as_str().unwrap_or("Gateway RPC failed");
                let message = crate::error_size::readable(message);
                if pending.inbox_list && err["code"] == -32601 {
                    Err("Method not found: inbox.list".into())
                } else {
                    let mut text: String = message.chars().take(512).collect();
                    if err["code"] == -32601 && !text.contains("-32601") {
                        text.insert_str(0, "-32601: ");
                    }
                    later::strip_trailing_markers(&mut text);
                    if text.ends_with("outcome unknown") {
                        text.push_str(" (gateway)");
                    }
                    if pending.send {
                        crate::core::queue::delivery::mark_unproven(&mut text, err);
                    }
                    if pending.prompt_submit {
                        push_submit_refusal(&mut text, &err["data"]["reason"]);
                    }
                    if pending.group_refusal {
                        failure::push_group_refusal(&mut text, &err["data"]);
                    }
                    if pending.correction {
                        later::push_correction_generation(&mut text, err);
                    }
                    // Keep `ADMITTED_NOTHING` last so existing `ends_with` callers keep working.
                    if err["data"]["reason"] == "runtime_draining" {
                        text.push_str(REASON_RUNTIME_DRAINING);
                    }
                    if err["data"]["admitted"] == false
                        || (pending.correction
                            && later::is_undelivered_correction(&err["data"]["reason"]))
                    {
                        text.push_str(crate::api::ADMITTED_NOTHING);
                    }
                    Err(text)
                }
            } else if frame.get("result").is_some() {
                let result = frame["result"].take();
                self.working.observe_result(
                    pending.prompt_submit,
                    pending.restores_questions,
                    &result,
                );
                if let Some(open) = result["open_requests"]
                    .as_array()
                    .filter(|_| pending.restores_questions)
                {
                    for req in open {
                        if let Some(method) = req["method"].as_str() {
                            self.question(req["id"].clone(), method.into(), req["params"].clone());
                        }
                    }
                }
                Ok(result)
            } else {
                Err("Invalid gateway response".into())
            };
            self.ui.emit(Event::Result { id, result });
        }
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
#[path = "transport_bounds_tests.rs"]
mod bounds_tests;

#[cfg(test)]
#[path = "transport_keepalive_tests.rs"]
mod keepalive_tests;
