//! Non-blocking, RFC 6455 fragmented WebSocket outbound queue with progress-based stall
//! detection and priority scheduling.
//!
//! `tungstenite 0.28` lets us send explicit `Message::Frame` fragments (`Text` `FIN=0`,
//! `Continue` `FIN=0..1`) via `WebSocketStream`'s `Sink<Message>` and automatically masks
//! client frames. Per RFC 6455 §5.4, WebSocket control frames (`Ping`/`Pong`) may be
//! interleaved between fragments of an in-flight data message, while a second `Text` data
//! message cannot begin until the active message's `FIN=1` fragment has been queued.
//! Urgent frames (`session.interrupt`, `approval.respond`, `Command::Reply`, `gateway.ping`,
//! and frames `<= 32 KiB`) may pass waiting files, but not earlier sends to the same
//! chat or room. The 10 s `WRITE_STALL` timer resets on each completed fragment
//! flush so active transfers keep making progress while dead sockets still time out.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::{Sink, Stream};
use serde_json::Value;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::{
    Bytes, Error, Message,
    protocol::frame::{
        Frame,
        coding::{Data as OpData, OpCode},
    },
};

use super::{Socket, Wire, socket_error};

/// Maximum time without a single fragment finishing flush before declaring the write stalled.
pub(super) const WRITE_STALL: Duration = Duration::from_secs(10);
/// Fragment size for large outgoing `Text` frames (256 ms/fragment at 1 Mbit/s).
pub(super) const FRAGMENT_BYTES: usize = 32 * 1024;
/// Frames up to this size get priority subject to same-destination send order.
const URGENT_MAX_BYTES: usize = 32 * 1024;

struct QueuedText {
    bytes: Bytes,
    rpc_id: Option<u64>,
    // Only a bulk send and its ordered followers need a destination.
    order: Option<Arc<SendOrder>>,
}

struct SendOrder {
    field: &'static str,
    id: String,
    profile: Option<String>,
}

impl SendOrder {
    fn for_send(method: &str, params: &Value) -> Option<Arc<Self>> {
        let field = if method == crate::groups_room::METHOD_GROUPS_SEND {
            "room_id"
        } else if crate::core::queue::reply_wire::is_send(method) {
            "session_id"
        } else {
            return None;
        };
        Some(Arc::new(Self {
            field,
            id: params[field].as_str()?.to_owned(),
            profile: params["profile"].as_str().map(str::to_owned),
        }))
    }

    fn matches(&self, params: &Value) -> bool {
        params[self.field].as_str() == Some(self.id.as_str())
            && self.profile.as_deref() == params["profile"].as_str()
    }
}

struct ActiveText {
    bytes: Bytes,
    offset: usize,
    rpc_id: Option<u64>,
    first_sent: bool,
}

pub(super) enum SocketIo {
    Read(Option<Result<Message, Error>>),
    Wrote,
}

#[derive(Default)]
struct Progress {
    id: u64,
    sent: usize,
    acked: usize,
}

pub(super) struct Outbound {
    progress: Progress,
    control: VecDeque<Message>,
    urgent: VecDeque<QueuedText>,
    bulk: VecDeque<QueuedText>,
    active: Option<ActiveText>,
    flushing: bool,
    flushing_done_id: Option<u64>,
    finished_rpcs: Vec<u64>,
    queued_at: HashMap<u64, Instant>,
    fragment: bool,
    stall_deadline: Option<Instant>,
    write_stall: Duration,
    read_first: bool,
}

impl Default for Outbound {
    fn default() -> Self {
        Self::with_stall(WRITE_STALL)
    }
}

fn is_urgent_method(method: Option<&str>) -> bool {
    matches!(
        method,
        Some(
            "session.interrupt"
                | "prompt.cancel"
                | "session.steer"
                | "session.redirect"
                | "approval.respond"
                | "gateway.ping"
                | "client.hello"
                | "client.capabilities"
        )
    )
}

fn utf8_floor_boundary(bytes: &[u8], mut index: usize) -> usize {
    if index >= bytes.len() {
        return bytes.len();
    }
    while index > 0 && (bytes[index] & 0b1100_0000) == 0b1000_0000 {
        index -= 1;
    }
    index
}

impl Outbound {
    pub(super) fn with_stall(write_stall: Duration) -> Self {
        Self {
            progress: Progress::default(),
            control: VecDeque::new(),
            urgent: VecDeque::new(),
            bulk: VecDeque::new(),
            active: None,
            flushing: false,
            flushing_done_id: None,
            finished_rpcs: Vec::new(),
            queued_at: HashMap::new(),
            fragment: false,
            stall_deadline: None,
            write_stall,
            read_first: true,
        }
    }

    pub(super) fn push_control(&mut self, msg: Message) {
        if matches!(msg, Message::Ping(_))
            && self.control.iter().any(|m| matches!(m, Message::Ping(_)))
        {
            return;
        }
        self.control.push_back(msg);
    }

    pub(super) fn push_frame(&mut self, mut frame: Value) {
        let is_reply = frame.get("result").is_some() || frame.get("error").is_some();
        let method = frame.get("method").and_then(Value::as_str);
        let urgent_method = is_urgent_method(method);
        let rpc_id = (!is_reply)
            .then(|| frame.get("id").and_then(Value::as_u64))
            .flatten();
        if let Some(id) = rpc_id {
            self.queued_at.insert(id, Instant::now());
        }
        let text = frame.to_string();
        let urgent = is_reply || urgent_method || text.len() <= URGENT_MAX_BYTES;
        let mut item = QueuedText {
            bytes: Bytes::from(text),
            rpc_id,
            order: None,
        };
        if !urgent {
            item.order = SendOrder::for_send(method.unwrap_or_default(), &frame["params"]);
            self.bulk.push_back(item);
            return;
        }
        // Search only waiting frames, newest first. Inserting immediately after
        // the last matching send (or follower) preserves FIFO without making
        // Stop wait for a file queued later. No wire text is decoded again.
        if !is_reply
            && let Some(i) = self.bulk.iter().rposition(|q| {
                q.order
                    .as_ref()
                    .is_some_and(|o| o.matches(&frame["params"]))
            })
        {
            item.order = self.bulk[i].order.clone();
            self.bulk.insert(i + 1, item);
            return;
        }
        // A reply may carry a typed password.
        if frame.get("result").is_some() {
            crate::secret::wipe_value(&mut frame);
        }
        self.urgent.push_back(item);
    }

    pub(super) fn is_mid_fragment(&self) -> bool {
        self.active.is_some() || (self.flushing && self.fragment)
    }

    /// A local flush may run several MiB ahead of a slow gateway. Interleave
    /// one WS Ping per MiB of an upload so an echoed marker proves the peer
    /// has actually consumed those fragments, even after the local FIN.
    pub(super) fn mark_upload(&mut self, pending: &HashMap<u64, super::Pending>) {
        let Some(active) = &self.active else { return };
        let Some(id) = active
            .rpc_id
            .filter(|id| pending.get(id).is_some_and(|p| p.upload))
        else {
            return;
        };
        let mib = active.offset / (1024 * 1024);
        if self.progress.id != id {
            self.progress = Progress {
                id,
                ..Default::default()
            };
        }
        if mib > self.progress.sent {
            self.progress.sent = mib;
            let marker = format!("upload:{id}:{mib}");
            self.control.push_back(Message::Ping(marker.into()));
        }
    }

    /// Ordinary keepalive Pongs, repeats, and retired IDs must not cover a
    /// stalled application. Each mark can advance the silence window once.
    pub(super) fn upload_progress(
        &mut self,
        pong: &[u8],
        pending: &HashMap<u64, super::Pending>,
    ) -> bool {
        let Some((id, mib)) = std::str::from_utf8(pong)
            .ok()
            .and_then(|s| s.strip_prefix("upload:"))
            .and_then(|s| s.split_once(':'))
        else {
            return false;
        };
        let p = &mut self.progress;
        if id.parse() != Ok(p.id) || !pending.get(&p.id).is_some_and(|r| r.upload) {
            return false;
        }
        let Ok(mib) = mib.parse::<usize>() else {
            return false;
        };
        if mib <= p.acked || mib > p.sent {
            return false;
        }
        p.acked = mib;
        true
    }

    pub(super) fn buffered(&self, id: u64) -> bool {
        self.queued_at.contains_key(&id)
    }

    pub(super) fn wrote_fragment(&self) -> bool {
        self.fragment
    }

    pub(super) fn has_work(&self) -> bool {
        self.flushing
            || !self.control.is_empty()
            || self.active.is_some()
            || !self.urgent.is_empty()
            || !self.bulk.is_empty()
    }

    pub(super) fn stall_deadline(&self) -> Option<Instant> {
        self.stall_deadline
    }

    /// Charge a request for time waiting for an answer, not time spent
    /// behind an earlier frame or flushing its own fragments.
    pub(super) fn refresh_finished_deadlines(
        &mut self,
        pending: &mut HashMap<u64, super::Pending>,
        next: &mut Option<Instant>,
    ) {
        for id in self.finished_rpcs.drain(..) {
            if let Some(start) = self.queued_at.remove(&id)
                && let Some(p) = pending.get_mut(&id)
            {
                p.deadline += start.elapsed();
                *next = Some(next.map_or(p.deadline, |d| d.min(p.deadline)));
            }
        }
    }

    pub(super) fn next_heartbeat(&self, next: Option<Instant>) -> Option<Instant> {
        (!self.is_mid_fragment()).then_some(next).flatten()
    }

    pub(super) fn arm_stall(&mut self) {
        self.stall_deadline
            .get_or_insert_with(|| Instant::now() + self.write_stall);
    }

    fn next_message(&mut self) -> Option<(Message, Option<u64>)> {
        if let Some(ctrl) = self.control.pop_front() {
            return Some((ctrl, None));
        }
        if self.active.is_none()
            && let Some(q) = self.urgent.pop_front().or_else(|| self.bulk.pop_front())
        {
            if q.bytes.len() <= FRAGMENT_BYTES {
                let frame = Frame::message(q.bytes, OpCode::Data(OpData::Text), true);
                return Some((Message::Frame(frame), q.rpc_id));
            }
            self.active = Some(ActiveText {
                bytes: q.bytes,
                offset: 0,
                rpc_id: q.rpc_id,
                first_sent: false,
            });
        }
        let act = self.active.as_mut()?;
        let raw_end = (act.offset + FRAGMENT_BYTES).min(act.bytes.len());
        let end = utf8_floor_boundary(&act.bytes, raw_end).max(act.offset + 1);
        let chunk = act.bytes.slice(act.offset..end);
        let opcode = if act.first_sent {
            OpCode::Data(OpData::Continue)
        } else {
            OpCode::Data(OpData::Text)
        };
        let is_final = end == act.bytes.len();
        act.offset = end;
        act.first_sent = true;
        let done_id = if is_final {
            let id = act.rpc_id;
            self.active = None;
            id
        } else {
            None
        };
        Some((
            Message::Frame(Frame::message(chunk, opcode, is_final)),
            done_id,
        ))
    }

    fn poll_step(&mut self, socket: &mut Socket, cx: &mut Context<'_>) -> Poll<Wire<()>> {
        if !self.flushing {
            if !self.has_work() {
                return Poll::Pending;
            }
            match Pin::new(&mut *socket).poll_ready(cx) {
                Poll::Pending => {
                    self.arm_stall();
                    return Poll::Pending;
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(socket_error(e))),
                Poll::Ready(Ok(())) => {
                    let Some((msg, done_id)) = self.next_message() else {
                        return Poll::Pending;
                    };
                    self.fragment = matches!(&msg, Message::Frame(f) if !f.header().is_final
                        || f.header().opcode == OpCode::Data(OpData::Continue));
                    if let Err(e) = Pin::new(&mut *socket).start_send(msg) {
                        return Poll::Ready(Err(socket_error(e)));
                    }
                    self.flushing = true;
                    self.flushing_done_id = done_id;
                }
            }
        }
        match Pin::new(&mut *socket).poll_flush(cx) {
            Poll::Pending => {
                self.arm_stall();
                Poll::Pending
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(socket_error(e))),
            Poll::Ready(Ok(())) => {
                self.flushing = false;
                self.stall_deadline = None;
                if let Some(id) = self.flushing_done_id.take() {
                    self.finished_rpcs.push(id);
                }
                Poll::Ready(Ok(()))
            }
        }
    }

    /// Cancel-safely alternates polling `socket` reads and at most one `<= 32 KiB` fragment write.
    pub(super) async fn drive_io(&mut self, socket: &mut Socket) -> Wire<SocketIo> {
        let read_first = self.read_first;
        self.read_first = !self.read_first;
        std::future::poll_fn(|cx| {
            let want_write = self.has_work();
            if read_first || !want_write {
                if let Poll::Ready(msg) = Pin::new(&mut *socket).poll_next(cx) {
                    return Poll::Ready(Ok(SocketIo::Read(msg)));
                }
                if want_write && let Poll::Ready(res) = self.poll_step(socket, cx) {
                    return Poll::Ready(res.map(|()| SocketIo::Wrote));
                }
            } else {
                if let Poll::Ready(res) = self.poll_step(socket, cx) {
                    return Poll::Ready(res.map(|()| SocketIo::Wrote));
                }
                if let Poll::Ready(msg) = Pin::new(&mut *socket).poll_next(cx) {
                    return Poll::Ready(Ok(SocketIo::Read(msg)));
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(test)]
pub(super) async fn send_message(socket: &mut Socket, message: Message) -> Wire<()> {
    use futures_util::SinkExt;
    tokio::time::timeout(WRITE_STALL, socket.send(message))
        .await
        .map_err(|_| super::WRITE_TIMEOUT)?
        .map_err(socket_error)
}

#[cfg(test)]
#[path = "send_queue_tests.rs"]
mod tests;
