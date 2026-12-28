//! One shell on the gateway, or on this PC when the gateway is here (`local.rs`): opening it, resuming it after a dropped connection, and ending it.
//!
//! The gateway runs the shell and hands out an identity for it. That identity opens the shell, so
//! it stays in memory and is never logged, shown, or saved.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;
use wings_protocol::api::Connection;
use wings_protocol::http_proxy::{
    HttpProxyClient, ProxyError, ScopedWsTicket, ScopedWsTicketRequest,
};
use wings_protocol::ws_tunnel::{UpstreamWsStream, WsMessage, open_upstream_ws_with_ticket_only};

use crate::live_rest::percent_encode;

const PATH: &str = "/api/host-terminal";
const SOCKET: &str = "host-terminal";
const PROTOCOL: &str = "hermes-gateway-v1";
const TICKET_PREFIX: &str = "hermes-gateway-ticket.";
pub(super) const META_PREFIX: &str = "\0HERMES_TERMINAL_META:";
pub(super) const EXITED_REASON: &str = "Process exited";
const START_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RETRIES: u32 = 5;
/// A connection that lasted this long starts the retry count again.
const STABLE_OPEN: Duration = Duration::from_secs(5);
const RETRY_BASE: Duration = Duration::from_millis(500);
const RETRY_CAP: Duration = Duration::from_secs(8);
/// Input kept while the connection is slow to take it.
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(500);
const POLL_PENDING: Duration = Duration::from_millis(10);

/// Where a shell runs. Every later connection for the shell uses exactly this.
#[derive(Clone)]
pub(super) struct Launch {
    pub(super) connection: Connection,
    pub(super) profile: String,
    pub(super) cwd: String,
    pub(super) shells: Shells,
}

/// Why a shell is no longer connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// The shell itself finished.
    Exited,
    /// The gateway no longer has it.
    Expired,
    /// The gateway does not offer terminals.
    Unsupported,
    /// The gateway refused this sign-in.
    Denied,
    /// Anything else, with a short reason.
    Lost(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Event {
    /// Connected. `resumed` means the same shell came back and its history follows.
    Open {
        shell: String,
        cwd: String,
        resumed: bool,
    },
    /// Program output. History being shown again must not be answered.
    Output {
        bytes: Vec<u8>,
        replay: bool,
    },
    Reconnecting,
    End(End),
}

#[derive(Default)]
struct State {
    out: Option<SyncSender<WsMessage>>,
    pending: Vec<WsMessage>,
    pending_bytes: usize,
    id: Option<String>,
    size: (usize, usize),
    closed: bool,
    /// The gateway may be starting a shell whose identity has not arrived yet.
    starting: bool,
    /// Held while a shell closed before it had an identity still has to be ended.
    ending: Option<Ending>,
}

struct Shared {
    launch: Launch,
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The shells one window started. The interface releases a closed terminal only on its next
/// pass, which never comes when the app is quitting, so closing ends them through this.
#[derive(Clone, Default)]
pub(super) struct Shells(Arc<Mutex<Vec<Weak<Shared>>>>);

impl Shells {
    fn add(&self, shell: &Arc<Shared>) {
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|s| s.strong_count() > 0);
        all.push(Arc::downgrade(shell));
    }
    pub(super) fn end_all(&self) {
        let all = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        all.iter()
            .filter_map(Weak::upgrade)
            .for_each(|s| finish(&s));
    }
    #[cfg(test)]
    pub(super) fn ref_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

/// Hangs up and ends the shell. Doing it twice is harmless.
fn finish(shared: &Shared) {
    let mut state = shared.lock();
    state.closed = true;
    hang_up(&mut state);
    if let Some(id) = state.id.take() {
        end_shell(shared.launch.clone(), id);
    } else if state.starting {
        // The connection's own thread ends it as soon as it learns the identity.
        state.ending.get_or_insert_with(Ending::begin);
    }
}

/// The terminal's end of the connection. Dropping it ends the shell.
pub(super) struct Link {
    shared: Arc<Shared>,
    pub(super) events: async_channel::Receiver<Event>,
}

impl Link {
    /// Opens a new shell, or the one named by `resume`.
    pub(super) fn open(launch: Launch, size: (usize, usize), resume: Option<ShellId>) -> Self {
        let state = State {
            size,
            id: resume.map(|r| r.0),
            starting: true,
            ..State::default()
        };
        let shared = Arc::new(Shared {
            launch,
            state: Mutex::new(state),
        });
        shared.launch.shells.add(&shared);
        // Bounded, so output waits at the gateway while the window is busy.
        let (tx, events) = async_channel::bounded(64);
        let worker = Arc::clone(&shared);
        let fallback = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("wings-terminal".into())
            .spawn(move || {
                run(&worker, &tx);
                let mut state = worker.lock();
                (state.starting, state.ending) = (false, None);
            });
        if spawned.is_err() {
            shared.lock().starting = false;
            let _ = fallback.try_send(Event::End(End::Lost(String::new())));
        }
        Self { shared, events }
    }

    /// Sends what the user typed. Returns `false` while disconnected.
    pub(super) fn send(&self, bytes: Vec<u8>) -> bool {
        let mut state = self.shared.lock();
        if state.out.is_none() || state.pending_bytes + bytes.len() > MAX_PENDING_BYTES {
            return false;
        }
        state.pending_bytes += bytes.len();
        state.pending.push(WsMessage::Binary(bytes));
        flush(&mut state);
        true
    }

    pub(super) fn resize(&self, cols: usize, rows: usize) {
        let mut state = self.shared.lock();
        state.size = (cols, rows);
        if state.out.is_some() {
            state.pending.push(resize_message(cols, rows));
            flush(&mut state);
        }
    }

    /// Lets go of the shell without ending it, so it can be opened again.
    pub(super) fn detach(&self) -> Option<ShellId> {
        let mut state = self.shared.lock();
        state.closed = true;
        hang_up(&mut state);
        state.id.take().map(ShellId)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        finish(&self.shared);
    }
}

/// Opens one particular shell; kept private to this module so it cannot be printed.
pub(super) struct ShellId(String);

fn resize_message(cols: usize, rows: usize) -> WsMessage {
    WsMessage::Text(format!("\x1b[RESIZE:{cols};{rows}]"))
}

fn hang_up(state: &mut State) {
    state.pending.clear();
    state.pending_bytes = 0;
    if let Some(out) = state.out.take() {
        let _ = out.try_send(WsMessage::Close(None));
    }
}

/// Hands waiting messages to the connection in order, keeping those it has no room for.
fn flush(state: &mut State) {
    let Some(out) = state.out.clone() else { return };
    let mut waiting = std::mem::take(&mut state.pending).into_iter();
    for message in waiting.by_ref() {
        let size = match &message {
            WsMessage::Binary(b) => b.len(),
            _ => 0,
        };
        match out.try_send(message) {
            Ok(()) => state.pending_bytes -= size,
            Err(TrySendError::Full(message)) => {
                state.pending.push(message);
                break;
            }
            // The reader notices the closed connection.
            Err(TrySendError::Disconnected(_)) => state.pending_bytes -= size,
        }
    }
    state.pending.extend(waiting);
}

/// Connects. Stops before the gateway would start a shell when `wanted` no longer holds.
fn dial(
    launch: &Launch,
    extra: &[(&str, &str)],
    wanted: impl Fn() -> bool,
) -> Result<UpstreamWsStream, End> {
    let lost = |e: ProxyError| match e {
        ProxyError::HttpStatus(401 | 403) => End::Denied,
        ProxyError::HttpStatus(404 | 405) => End::Unsupported,
        e => End::Lost(e.to_string()),
    };
    let request = ScopedWsTicketRequest {
        socket: SOCKET.into(),
        ..ScopedWsTicketRequest::default()
    };
    let client = HttpProxyClient::new(launch.connection.clone()).map_err(lost)?;
    let ticket = match client
        .mint_scoped_ws_ticket_outcome(&request)
        .map_err(lost)?
    {
        ScopedWsTicket::Issued(ticket) => ticket,
        ScopedWsTicket::Unavailable(status) => return Err(lost(ProxyError::HttpStatus(status))),
    };
    if !wanted() {
        return Err(End::Lost(String::new()));
    }
    let mut query: Vec<String> = extra
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect();
    if !launch.profile.is_empty() {
        query.push(format!("profile={}", percent_encode(&launch.profile)));
    }
    let protocols = [PROTOCOL.to_owned(), format!("{TICKET_PREFIX}{ticket}")];
    open_upstream_ws_with_ticket_only(&launch.connection, PATH, Some(&query.join("&")), &protocols)
        .map_err(lost)
}

fn close_reason(info: Option<(u16, String)>) -> End {
    match info {
        Some((4410, reason)) if reason == EXITED_REASON => End::Exited,
        Some((4410, _)) => End::Expired,
        Some((4401 | 4403, _)) => End::Denied,
        // Taken over elsewhere, or the gateway is full: reconnecting would not help.
        Some((4409 | 1013, reason)) => End::Lost(reason),
        _ => End::Lost(String::new()),
    }
}

/// Whether trying again could bring the same shell back.
fn is_passing(info: Option<&(u16, String)>) -> bool {
    !matches!(info, Some((4401 | 4403 | 4409 | 4410 | 1013, _)))
}

struct Meta {
    shell: String,
    cwd: String,
    id: Option<String>,
    truncated: bool,
}

fn read_meta(text: &str) -> Option<Meta> {
    let value: Value = serde_json::from_str(text.strip_prefix(META_PREFIX)?).ok()?;
    let text = |k: &str| value[k].as_str().unwrap_or_default().trim().to_owned();
    let shell = text("shell");
    (!shell.is_empty()).then(|| Meta {
        shell,
        cwd: text("cwd"),
        id: Some(text("terminalId")).filter(|id| !id.is_empty()),
        truncated: value["truncated"].as_bool() == Some(true),
    })
}

enum Outcome {
    /// Finished for good.
    End(End),
    /// The connection dropped while the shell was running.
    Dropped(Option<Instant>),
    /// Nobody is listening any more.
    Abandoned,
}

fn run(shared: &Shared, events: &async_channel::Sender<Event>) {
    let mut retries = 0;
    loop {
        let known = shared.lock().id.is_some();
        match connect(shared, events) {
            Outcome::Abandoned => return,
            Outcome::End(end) => {
                if matches!(end, End::Exited | End::Expired) {
                    shared.lock().id = None;
                }
                let _ = events.send_blocking(Event::End(end));
                return;
            }
            Outcome::Dropped(opened) => {
                if opened.is_some_and(|at| at.elapsed() >= STABLE_OPEN) {
                    retries = 0;
                }
                let resumable = shared.lock().id.is_some();
                if !resumable || retries >= MAX_RETRIES || (!known && opened.is_none()) {
                    let _ = events.send_blocking(Event::End(End::Lost(String::new())));
                    return;
                }
                if events.send_blocking(Event::Reconnecting).is_err() {
                    return;
                }
                let until = Instant::now() + (RETRY_BASE * 2_u32.pow(retries)).min(RETRY_CAP);
                retries += 1;
                while Instant::now() < until {
                    if shared.lock().closed {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

fn connect(shared: &Shared, events: &async_channel::Sender<Event>) -> Outcome {
    let (attach, (cols, rows)) = {
        let mut state = shared.lock();
        if state.closed {
            return Outcome::Abandoned;
        }
        state.starting = state.id.is_none();
        (state.id.clone(), state.size)
    };
    let (cols, rows) = (cols.to_string(), rows.to_string());
    let mut extra = vec![("cols", cols.as_str()), ("rows", rows.as_str())];
    match &attach {
        Some(id) => extra.push(("attach", id)),
        None => extra.push(("cwd", &shared.launch.cwd)),
    }
    let wanted = || !shared.lock().closed;
    #[cfg(windows)]
    let own = super::local::is_for(&shared.launch);
    #[cfg(not(windows))]
    let own = false;
    let stream = match own {
        #[cfg(windows)]
        true => {
            let size = shared.lock().size;
            super::local::open(&shared.launch.cwd, size).map_err(|e| End::Lost(e.to_string()))
        }
        _ => dial(&shared.launch, &extra, wanted),
    };
    let stream = match stream {
        Ok(stream) => stream,
        Err(End::Lost(_)) if attach.is_some() => return Outcome::Dropped(None),
        Err(end) => return Outcome::End(end),
    };
    // What the gateway sends first is history; a shell of our own has none.
    let result = pump(shared, events, &stream, attach.as_deref(), !own);
    let mut state = shared.lock();
    state.out = None;
    (state.pending, state.pending_bytes) = (Vec::new(), 0);
    result
}

fn pump(
    shared: &Shared,
    events: &async_channel::Sender<Event>,
    stream: &UpstreamWsStream,
    attach: Option<&str>,
    has_history: bool,
) -> Outcome {
    let started = Instant::now();
    let (mut opened, mut replay) = (None, false);
    loop {
        let wait = {
            let mut state = shared.lock();
            if state.closed && opened.is_some() {
                return Outcome::Abandoned;
            }
            flush(&mut state);
            if state.pending.is_empty() {
                POLL
            } else {
                POLL_PENDING
            }
        };
        let message = match stream.inbound.recv_timeout(wait) {
            Ok(Ok(message)) => message,
            Err(RecvTimeoutError::Timeout) => {
                if opened.is_none() && started.elapsed() > START_TIMEOUT {
                    return Outcome::Dropped(None);
                }
                continue;
            }
            Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => return Outcome::Dropped(opened),
        };
        let bytes = match message {
            WsMessage::Text(text) if text.starts_with(META_PREFIX) => {
                let Some(meta) = read_meta(&text) else {
                    return Outcome::End(End::Lost(String::new()));
                };
                if attach.is_some() && meta.id.as_deref() != attach {
                    return Outcome::End(End::Lost(String::new()));
                }
                let mut state = shared.lock();
                if state.closed {
                    // Closed while it was starting: end the shell now that it has a name.
                    drop(state);
                    if let Some(id) = meta.id {
                        end_shell(shared.launch.clone(), id);
                    }
                    let _ = stream.outbound.try_send(WsMessage::Close(None));
                    return Outcome::Abandoned;
                }
                (state.id, state.starting) = (meta.id, false);
                state.out = Some(stream.outbound.clone());
                let (cols, rows) = state.size;
                if attach.is_some() && meta.truncated {
                    // A program drawing the whole screen redraws only when its size changes.
                    let step = if rows > 1 { rows - 1 } else { rows + 1 };
                    state.pending.push(resize_message(cols, step));
                }
                state.pending.push(resize_message(cols, rows));
                flush(&mut state);
                drop(state);
                (opened, replay) = (Some(Instant::now()), has_history);
                let event = Event::Open {
                    shell: meta.shell,
                    cwd: meta.cwd,
                    resumed: attach.is_some(),
                };
                if events.send_blocking(event).is_err() {
                    return Outcome::Abandoned;
                }
                continue;
            }
            WsMessage::Text(text) => text.into_bytes(),
            WsMessage::Binary(bytes) => bytes,
            WsMessage::Close(info) if is_passing(info.as_ref()) => return Outcome::Dropped(opened),
            WsMessage::Close(info) => return Outcome::End(close_reason(info)),
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
        };
        if opened.is_none() {
            continue;
        }
        let event = Event::Output {
            bytes,
            replay: std::mem::take(&mut replay),
        };
        if events.send_blocking(event).is_err() {
            return Outcome::Abandoned;
        }
    }
}

static ENDING: AtomicUsize = AtomicUsize::new(0);
static ENDED: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Counts one shell being ended until dropped, so quitting can wait for it.
struct Ending;

impl Ending {
    fn begin() -> Self {
        ENDING.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        ENDING.fetch_sub(1, Ordering::AcqRel);
        ENDED.1.notify_all();
    }
}

/// Asks the gateway to end a shell. A gateway that cannot be reached ends it by itself once
/// nobody has been attached for a while.
fn end_shell(launch: Launch, id: String) {
    let ending = Ending::begin();
    // Without a thread nothing can be done, and dropping the job stops the wait as well.
    let _ = std::thread::Builder::new()
        .name("wings-terminal-end".into())
        .spawn(move || {
            let _ending = ending;
            for attempt in 0..3 {
                std::thread::sleep(RETRY_BASE * attempt);
                match dial(&launch, &[("attach", &id), ("action", "close")], || true) {
                    Ok(stream) => {
                        let closed = |m: &WsMessage| matches!(m, WsMessage::Close(_));
                        let until = Instant::now() + START_TIMEOUT;
                        while Instant::now() < until {
                            match stream.inbound.recv_timeout(POLL) {
                                Ok(Ok(message)) if !closed(&message) => {}
                                Err(RecvTimeoutError::Timeout) => {}
                                _ => break,
                            }
                        }
                        break;
                    }
                    Err(End::Lost(_)) => {}
                    Err(_) => break,
                }
            }
        });
}

/// Waits up to `limit` for shells that are being ended, so quitting leaves none behind.
pub(super) fn wait_for_ended(limit: Duration) {
    let until = Instant::now() + limit;
    let mut guard = ENDED.0.lock().unwrap_or_else(|e| e.into_inner());
    while ENDING.load(Ordering::Acquire) > 0 {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let step = left.min(Duration::from_millis(20));
        guard = match ENDED.1.wait_timeout(guard, step) {
            Ok((guard, _)) => guard,
            Err(e) => e.into_inner().0,
        };
    }
}
