//! Requests the window showing a chat answers from its own panes: `theme.apply`, `preview.read`,
//! `preview.act`, `terminal.read`, `window.read` and `tour` (Desktop `WINDOW_OWNED_REQUESTS`).
//!
//! Each request belongs to the connection, profile and session that raised it, and is handed out
//! once. The gateway delivers an unanswered request again after a reconnect; one that already
//! acted must not act twice, so the second delivery is answered with an error.
use super::*;
use crate::api::SESSION_INTERRUPTED;
use std::collections::VecDeque;

const KINDS: [&str; 6] = [
    "preview.act",
    "preview.read",
    "terminal.read",
    "theme.apply",
    "tour",
    "window.read",
];
const MAX_OPEN: usize = 16;
const MAX_DONE: usize = 64;
pub const NOT_SHOWN: &str = "This window is not showing the session.";
const REPEATED: &str = "The connection dropped while this ran, so its result is unknown. \
    It was not run again.";
const TOO_MANY: &str = "Too many requests are waiting for this window.";

/// Names one request on one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowRequestKey {
    slot: u64,
    epoch: uuid::Uuid,
    id: Value,
    pub profile: String,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowRequest {
    pub key: WindowRequestKey,
    pub method: String,
    pub params: Value,
}

#[derive(Default)]
pub(in crate::core) struct WindowRequests {
    waiting: Vec<WindowRequest>,
    /// Handed to a window and not answered yet.
    open: Vec<WindowRequestKey>,
    /// Handed out before, by connection and request.
    done: VecDeque<(u64, Value, String)>,
}

impl WindowRequests {
    fn drop_where(&mut self, gone: impl Fn(&WindowRequestKey) -> bool) {
        self.waiting.retain(|r| !gone(&r.key));
        self.open.retain(|k| !gone(k));
    }
}

impl Client {
    /// Every request that arrived since the last call. The caller answers each one.
    pub fn take_window_requests(&mut self) -> Vec<WindowRequest> {
        let taken = std::mem::take(&mut self.window_requests.waiting);
        let state = &mut self.window_requests;
        for r in &taken {
            state.open.push(r.key.clone());
            if state.done.len() >= MAX_DONE {
                state.done.pop_front();
            }
            let what = (r.key.slot, r.key.id.clone(), r.method.clone());
            state.done.push_back(what);
        }
        taken
    }

    pub(in crate::core) fn window_request_on(&self, slot: u64) -> bool {
        let all = &self.window_requests;
        let mut keys = all.waiting.iter().map(|r| &r.key).chain(&all.open);
        keys.any(|k| k.slot == slot)
    }

    /// Whether the gateway still waits for `key`. Ask again before each step that acts.
    pub fn window_request_open(&self, key: &WindowRequestKey) -> bool {
        self.window_requests.open.contains(key)
            && self
                .slot_state(key.slot)
                .is_some_and(|(phase, epoch, profile, _)| {
                    phase == Phase::Online && epoch == key.epoch && profile == key.profile
                })
    }

    /// Answers `key` with `{value}`: the result as JSON text, empty when there is nothing to
    /// show. An `Err` refuses. False when nothing waits for it any more.
    pub fn answer_window_request(
        &mut self,
        key: &WindowRequestKey,
        answer: Result<Option<Value>, String>,
    ) -> bool {
        let live = self.window_request_open(key);
        self.window_requests.open.retain(|k| k != key);
        let back = self.slot;
        if !live || !self.activate(key.slot) {
            return false;
        }
        let result =
            answer.map(|v| json!({"value": v.map_or_else(String::new, |v| v.to_string())}));
        let id = key.id.clone();
        let sent = self.tx.send(Command::Reply { id, result }).is_ok();
        self.activate(back);
        sent
    }

    /// Queues a request of these kinds; true when it is dealt with. One for a chat that is still
    /// attaching is left for `route_frame` to hold.
    pub(in crate::core) fn park_window_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> bool {
        let session = field(params, "session_id");
        if !KINDS.contains(&method) || session.is_empty() || !self.in_scope(params) {
            return false;
        }
        let slot = self.slot;
        let tab = self
            .tabs
            .iter()
            .find(|t| t.slot == slot && t.chat.id == session);
        let Some(view) = tab.map(|t| t.view_id) else {
            return false;
        };
        let stopping = self
            .pending
            .values()
            .any(|p| p.owner == Some(view) && matches!(p.action, Action::Stop));
        let state = &self.window_requests;
        let repeated = state
            .done
            .iter()
            .any(|(at, done, kind)| *at == slot && done == id && kind == method);
        let refusal = if stopping {
            SESSION_INTERRUPTED
        } else if repeated {
            REPEATED
        } else if state.waiting.len() + state.open.len() >= MAX_OPEN {
            TOO_MANY
        } else {
            let key = WindowRequestKey {
                slot,
                epoch: self.sidebar_epoch,
                id: id.clone(),
                profile: self.profile().to_owned(),
                session: session.to_owned(),
            };
            self.window_requests.waiting.retain(|r| r.key.id != *id);
            self.window_requests.waiting.push(WindowRequest {
                key,
                method: method.to_owned(),
                params: params.clone(),
            });
            return true;
        };
        let _ = self.tx.send(Command::Reply {
            id: id.clone(),
            result: Err(refusal.into()),
        });
        true
    }

    /// `request.cancel` names a request on this connection.
    pub(in crate::core) fn cancel_window_request(&mut self, params: &Value) {
        if field(params, "type") == "request.cancel" && self.in_scope(params) {
            let (slot, id) = (self.slot, &params["payload"]["id"]);
            self.window_requests
                .drop_where(|k| k.slot == slot && k.id == *id);
        }
    }

    /// Stop ends whatever the chat was having this window do.
    pub(in crate::core) fn stop_window_requests(&mut self) {
        let (slot, session) = (self.slot, self.chat.id.clone());
        self.window_requests
            .drop_where(|k| k.slot == slot && k.session == session);
    }
}

#[cfg(test)]
#[path = "window_requests_tests.rs"]
mod tests;
