//! Approval card receipts (`approval.received`) and queue replay (`approval.pending`).
//!
//! A receipt tells the gateway that a card reached the screen. A replay re-reads the
//! gateway's approval queue after a chat reopens, dropping cards that were settled
//! elsewhere and restoring ones the snapshot missed.
use super::{Client, Phase, Question, Tab, field};
use crate::api::{Command, Event};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Marks one approval card as shown; result `{acknowledged}`.
pub const APPROVAL_RECEIVED_METHOD: &str = "approval.received";
/// Lists a session's unresolved approvals; result `{approvals}`.
pub const APPROVAL_PENDING_METHOD: &str = "approval.pending";
/// First receipt RPC id. Receipts leave from a read-only projection, so they cannot
/// draw from `Client::next_id`; this range stays exact as a JSON double and their
/// replies match no pending action.
const RECEIPT_ID_BASE: u64 = 1 << 52;

/// Cap on tracked tab view ids in `MUTATIONS`; evicting the oldest advances `floor`
/// so a probe captured before eviction can never match a later read.
const MAX_MUTATION_VIEWS: usize = 4_096;

struct MutationEpochs {
    next: u64,
    floor: u64,
    by_view: HashMap<u64, u64>,
}

impl MutationEpochs {
    fn new() -> Self {
        Self {
            next: 1,
            floor: 0,
            by_view: HashMap::new(),
        }
    }

    fn bump(&mut self, view_id: u64) {
        if self.by_view.len() >= MAX_MUTATION_VIEWS
            && !self.by_view.contains_key(&view_id)
            && let Some((oldest, seq)) = self
                .by_view
                .iter()
                .min_by_key(|&(_, &seq)| seq)
                .map(|(&view, &seq)| (view, seq))
        {
            self.by_view.remove(&oldest);
            self.floor = self.floor.max(seq);
        }
        let seq = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.by_view.insert(view_id, seq);
    }

    fn get(&self, view_id: u64) -> u64 {
        self.by_view.get(&view_id).copied().unwrap_or(self.floor)
    }
}

static MUTATIONS: OnceLock<Mutex<MutationEpochs>> = OnceLock::new();

/// Records an approval-queue change on `view_id` so earlier `PendingProbe`s cannot
/// apply a stale `approval.pending` reply even if the queue returns to the same IDs.
pub fn note_approval_mutation(view_id: u64) {
    MUTATIONS
        .get_or_init(|| Mutex::new(MutationEpochs::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .bump(view_id);
}

fn approval_mutation_epoch(view_id: u64) -> u64 {
    MUTATIONS.get().map_or(0, |m| {
        m.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(view_id)
    })
}

/// Receipts already sent, so re-projecting a card never sends a second one.
#[derive(Debug, Default)]
pub struct ApprovalSync {
    issued: Cell<u64>,
    /// `(session_id, request_id)` to the newest tab binding that sent the receipt.
    sent: RefCell<HashMap<(String, String), u64>>,
}

/// Chat state captured when `approval.pending` was sent. A reply is applied only
/// while the chat still matches it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingProbe {
    view: u64,
    binding: u64,
    session: String,
    generation: u64,
    mutation_epoch: u64,
    queue: Vec<Value>,
}

impl PendingProbe {
    fn capture(tab: &Tab) -> Self {
        Self {
            view: tab.view_id,
            binding: tab.binding,
            session: tab.chat.id.clone(),
            generation: tab.chat.generation,
            mutation_epoch: approval_mutation_epoch(tab.view_id),
            queue: approvals(tab).map(|q| q.id.clone()).collect(),
        }
    }
}

fn approvals(tab: &Tab) -> impl Iterator<Item = &Question> {
    tab.chat.questions.iter().filter(|q| q.approval)
}

/// Returns the gateway queue id of approval `q`: the prompt id for a generation-bound
/// prompt, or the payload's `request_id` for a server request.
pub fn approval_request_id(q: &Question) -> Option<&str> {
    let id = match q.generation {
        Some(_) => &q.id,
        None => &q.data["request_id"],
    };
    id.as_str().filter(|id| q.approval && !id.is_empty())
}

/// Builds prompt data for a replayed approval, or `None` when it names nothing to approve.
fn restored_prompt(pending: &Value, id: &str, generation: u64) -> Option<Value> {
    let subject = super::approval::subject(pending)?;
    if subject.trim().is_empty() && pending["edit"].as_object().is_none_or(Map::is_empty) {
        return None;
    }
    let mut data = pending.clone();
    data["prompt_id"] = json!(id);
    data["execution_generation"] = json!(generation);
    if !pending["description"].is_string() {
        data["description"] = json!("dangerous command");
    }
    if !pending["choices"].is_array() {
        // `Question::allows` still applies `allow_session`, `allow_permanent`, and
        // `smart_denied` to these defaults.
        data["choices"] = json!(["once", "session", "always", "deny"]);
    }
    Some(data)
}

impl Client {
    /// Sends `approval.received` once for each unanswered approval card on `tab`, and
    /// again only after the tab rebinds (a reconnect may have lost the first receipt).
    /// Returns the number of receipts sent.
    pub fn ack_mounted_approvals(&self, tab: &Tab, sync: &ApprovalSync) -> usize {
        let session = tab.chat.id.as_str();
        if self.phase != Phase::Online
            || tab.slot != self.slot
            || session.is_empty()
            || self.opening_tab(tab.view_id)
        {
            return 0;
        }
        let shown: HashSet<&str> = approvals(tab).filter_map(approval_request_id).collect();
        let mut sent = sync.sent.borrow_mut();
        sent.retain(|(s, id), _| s != session || shown.contains(id.as_str()));
        let mut count = 0;
        for id in approvals(tab)
            .filter(|q| !q.waiting)
            .filter_map(approval_request_id)
        {
            let key = (session.to_owned(), id.to_owned());
            if sent.get(&key).is_some_and(|&at| at >= tab.binding) {
                continue;
            }
            let serial = sync.issued.get();
            sync.issued.set(serial + 1);
            let params = json!({
                "session_id": session, "request_id": id, "profile": crate::remote_owner::wire_profile(self.profile()),
            });
            let receipt = Command::Rpc {
                id: RECEIPT_ID_BASE + serial,
                method: APPROVAL_RECEIVED_METHOD.into(),
                params,
            };
            if self.tx.send(receipt).is_err() {
                break;
            }
            sent.insert(key, tab.binding);
            count += 1;
        }
        count
    }

    /// Returns the probe and `approval.pending` params for the routed chat, or `None`
    /// while it is offline or has no session.
    pub fn pending_approvals_probe(&self) -> Option<(PendingProbe, Value)> {
        let tab = self.active_tab()?;
        (self.phase == Phase::Online && !tab.chat.id.is_empty()).then(|| {
            let probe = PendingProbe::capture(tab);
            let params = json!({"session_id": probe.session});
            (probe, params)
        })
    }

    /// Applies an `approval.pending` reply to the routed chat: drops approvals the
    /// gateway no longer lists and restores missing ones. Existing cards are left as
    /// they are because they carry more detail than the reply. Returns `false` when the
    /// reply is malformed, out of scope, or older than the chat's current queue.
    pub fn apply_pending_approvals(&mut self, probe: &PendingProbe, reply: &Value) -> bool {
        let Some(listed) = reply["approvals"].as_array() else {
            return false;
        };
        if !self.in_scope(reply)
            || self.active_tab().map(PendingProbe::capture).as_ref() != Some(probe)
        {
            return false;
        }
        let listed: Vec<(&str, &Value)> = listed
            .iter()
            .filter_map(|p| Some((p["request_id"].as_str().filter(|s| !s.is_empty())?, p)))
            .collect();
        let ids: HashSet<&str> = listed.iter().map(|(id, _)| *id).collect();
        let chat = &mut self.chat;
        let before = chat.questions.len();
        chat.questions
            .retain(|q| approval_request_id(q).is_none_or(|id| ids.contains(id)));
        let mut mutated = chat.questions.len() != before;
        for (id, pending) in listed {
            let known = chat
                .questions
                .iter()
                .any(|q| approval_request_id(q) == Some(id));
            if !known && let Some(data) = restored_prompt(pending, id, probe.generation) {
                chat.ask(json!(id), Some(probe.generation), true, data);
                mutated = true;
            }
        }
        if mutated {
            self.invalidate_pane();
            note_approval_mutation(probe.view);
        }
        true
    }

    /// Records an approval-queue mutation when `event` routes an approval change to
    /// an attached tab. Call right before `route_frame` in `Client::dispatch_frame`.
    pub fn note_approval_frame(&self, event: &Event, through: u64) {
        let (kind, params) = match event {
            Event::Notification { method, params } if method == "event" => {
                (field(params, "type"), params)
            }
            Event::Request { method, params, .. } if method == "approval" => ("approval", params),
            _ => return,
        };
        let payload = &params["payload"];
        if !self.in_scope(params) || !self.in_scope(payload) {
            return;
        }
        let mut session = field(params, "session_id");
        if kind == "request.cancel" {
            for tab in self
                .tabs
                .iter()
                .filter(|t| t.slot == self.slot && (session.is_empty() || t.chat.id == session))
            {
                note_approval_mutation(tab.view_id);
            }
            return;
        }
        if kind == "approval.cancelled" && session.is_empty() {
            session = field(payload, "session_id");
        }
        if !matches!(
            kind,
            "approval" | "approval.request" | "approval.settled" | "approval.cancelled"
        ) || session.is_empty()
        {
            return;
        }
        if let Some(tab) = self
            .tabs
            .iter()
            .find(|t| t.slot == self.slot && t.chat.id == session)
            .filter(|t| t.binding <= through && !self.opening_tab(t.view_id))
        {
            note_approval_mutation(tab.view_id);
        }
    }
}

#[cfg(test)]
#[path = "approval_sync_tests.rs"]
mod tests;
