//! Upstream `6ecdb1f5` WebSocket notification dispatch (`W3-C` / `M-15`).
//!
//! Handles the 19 native-relevant `BackendGatewayEventMap` notifications not
//! already wired in `events.rs` (excluding `model_catalog.changed`,
//! `message.reaction`, and `wake.detected`, and excluding `rollback.session_diff`
//! which is a canonical request/response RPC in `rollback.rs`).
//!
//! Applies direct reducer updates where `Chat` / `DisplayState` / `tts` own the
//! state (MoA reasoning lines, `review.summary`, `plugin.card`, `browser.progress`,
//! `display.install.done`, `voice.interrupted`) and records bounded, epoch-fenced
//! event envelopes per `Client` so app-layer surfaces can drain them safely.

use super::super::*;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use tokio::sync::mpsc::WeakUnboundedSender;

const MAX_CLIENTS: usize = 64;
const MAX_EVENTS: usize = 256;
const MAX_DEDUPE_KEYS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotEpoch {
    slot: u64,
    epoch: uuid::Uuid,
    profile: String,
    url: String,
}

struct QueuedEvent {
    fence: SlotEpoch,
    kind: &'static str,
    body: Value,
}

struct DedupeEntry {
    fence: SlotEpoch,
    key: String,
}

#[derive(Default)]
struct Inbox {
    events: VecDeque<QueuedEvent>,
    dedupe: VecDeque<DedupeEntry>,
}

type Registry = Vec<(WeakUnboundedSender<Command>, Inbox)>;

fn registry() -> &'static Mutex<Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(Vec::new()))
}

fn same_client(weak: &WeakUnboundedSender<Command>, tx: &Tx) -> bool {
    weak.upgrade().is_some_and(|u| u.same_channel(tx))
}

fn fence_live(client: &Client, fence: &SlotEpoch) -> bool {
    client
        .slot_state(fence.slot)
        .is_some_and(|(phase, ep, p, u)| {
            phase == Phase::Online && ep == fence.epoch && p == fence.profile && u == fence.url
        })
}

fn prune_stale(client: &Client, inbox: &mut Inbox) {
    inbox.events.retain(|e| fence_live(client, &e.fence));
    inbox.dedupe.retain(|d| fence_live(client, &d.fence));
}

fn with_inbox_mut<R>(client: &Client, f: impl FnOnce(&mut Inbox) -> R) -> R {
    let tx = client.root_tx();
    let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(w, _)| w.strong_count() > 0);
    if let Some(idx) = guard.iter().position(|(w, _)| same_client(w, tx)) {
        prune_stale(client, &mut guard[idx].1);
        return f(&mut guard[idx].1);
    }
    if guard.len() >= MAX_CLIENTS {
        guard.remove(0);
    }
    guard.push((tx.downgrade(), Inbox::default()));
    let last = guard.len() - 1;
    f(&mut guard[last].1)
}

fn with_inbox_existing<R>(client: &Client, f: impl FnOnce(&mut Inbox) -> R) -> Option<R> {
    let tx = client.root_tx();
    let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|(w, _)| w.strong_count() > 0);
    let idx = guard.iter().position(|(w, _)| same_client(w, tx))?;
    prune_stale(client, &mut guard[idx].1);
    Some(f(&mut guard[idx].1))
}

fn fences_ok(chat: &Chat, params: &Value, payload: &Value) -> bool {
    let sub = field(params, "subscription_id");
    let epoch = field(params, "replay_epoch");
    let seq = params["seq"].as_u64().unwrap_or_default();
    let generation = params["execution_generation"]
        .as_u64()
        .or_else(|| payload["execution_generation"].as_u64())
        .unwrap_or(chat.generation);
    (sub.is_empty() || chat.subscription.is_empty() || sub == chat.subscription)
        && (epoch.is_empty() || chat.epoch.is_empty() || epoch == chat.epoch)
        && (seq == 0 || seq > chat.seq)
        && generation >= chat.generation
}

fn append_reasoning_chunk(chat: &mut Chat, chunk: &str, replace: bool) {
    if chunk.is_empty() {
        return;
    }
    let idx = match chat.reasoning {
        Some(i) if i < chat.rows.len() => i,
        _ => {
            let i = chat.push("reasoning", String::new());
            chat.reasoning = Some(i);
            i
        }
    };
    if commands::redact::append_reasoning(&mut chat.rows[idx], chunk, replace, None) {
        chat.changed();
    }
}

fn canonical_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "moa.aggregating" => Some("moa.aggregating"),
        "moa.phase" => Some("moa.phase"),
        "moa.progress" => Some("moa.progress"),
        "moa.reference" => Some("moa.reference"),
        "browser.progress" => Some("browser.progress"),
        "bot_relay.outbox.pending" => Some("bot_relay.outbox.pending"),
        "display.install.done" => Some("display.install.done"),
        "display.install.log" => Some("display.install.log"),
        "free_tier.challenge" => Some("free_tier.challenge"),
        "onboarding.ended" => Some("onboarding.ended"),
        "review.summary" => Some("review.summary"),
        "setup.ready" => Some("setup.ready"),
        "preview.open" => Some("preview.open"),
        "preview.close" => Some("preview.close"),
        "preview.restart.progress" => Some("preview.restart.progress"),
        "preview.restart.complete" => Some("preview.restart.complete"),
        "pane.reveal" => Some("pane.reveal"),
        "tip.show" => Some("tip.show"),
        "plugin.card" => Some("plugin.card"),
        "voice.interrupted" => Some("voice.interrupted"),
        "voice.partial" => Some("voice.partial"),
        "voice.status" => Some("voice.status"),
        "voice.transcript" => Some("voice.transcript"),
        _ => None,
    }
}

fn is_global_kind(kind: &'static str) -> bool {
    matches!(
        kind,
        "display.install.log"
            | "display.install.done"
            | "bot_relay.outbox.pending"
            | "free_tier.challenge"
            | "onboarding.ended"
            | "setup.ready"
    )
}

enum SessionGate {
    Unmatched,
    Active(Vec<usize>),
    Rejected,
}

impl Client {
    /// Returns `true` when `event_type` is one of the 22 gateway WS notifications
    /// dispatched by `Self::upstream_event`.
    pub fn is_upstream_event(event_type: &str) -> bool {
        canonical_kind(event_type).is_some()
    }

    /// Drains all live, in-epoch upstream WS events oldest-first.
    pub fn take_upstream_events(&self) -> Vec<Value> {
        with_inbox_existing(self, |inbox| {
            inbox.events.drain(..).map(|e| e.body).collect()
        })
        .unwrap_or_default()
    }

    /// Drains only live upstream WS events matching `event_type`, preserving order
    /// of remaining buffered events.
    pub fn take_upstream_events_for_type(&self, event_type: &str) -> Vec<Value> {
        with_inbox_existing(self, |inbox| {
            let mut matched = Vec::new();
            let mut kept = VecDeque::with_capacity(inbox.events.len());
            while let Some(ev) = inbox.events.pop_front() {
                if ev.kind == event_type {
                    matched.push(ev.body);
                } else {
                    kept.push_back(ev);
                }
            }
            inbox.events = kept;
            matched
        })
        .unwrap_or_default()
    }

    /// Returns the number of live upstream WS events currently buffered.
    pub fn upstream_event_count(&self) -> usize {
        with_inbox_existing(self, |inbox| inbox.events.len()).unwrap_or(0)
    }

    /// Drops all buffered upstream WS events and dedupe markers for this client.
    pub fn clear_upstream_events(&self) {
        let tx = self.root_tx();
        let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(w, _)| w.strong_count() > 0 && !same_client(w, tx));
    }

    fn current_fence(&self) -> SlotEpoch {
        let url = self
            .connection
            .as_ref()
            .map_or_else(String::new, |c| c.url.clone());
        SlotEpoch {
            slot: self.slot,
            epoch: self.sidebar_epoch,
            profile: self.profile().to_owned(),
            url,
        }
    }

    fn frame_will_buffer(&self, sid: &str, through: u64) -> bool {
        if sid.is_empty() {
            return false;
        }
        let owner = self
            .tabs
            .iter()
            .position(|t| t.slot == self.slot && t.chat.id == sid);
        if let Some(index) = owner.filter(|&i| self.tabs[i].binding <= through) {
            return self.opening_tab(self.tabs[index].view_id);
        }
        self.bot_attaching(through)
            || self.pending.iter().any(|(&rpc, p)| {
                rpc <= through
                    && matches!(
                        p.action,
                        Action::Create
                            | Action::Resume
                            | Action::CompactResume(_)
                            | Action::BotAttach(_)
                    )
            })
    }

    fn session_gate(
        &self,
        sid: &str,
        through: u64,
        params: &Value,
        payload: &Value,
    ) -> SessionGate {
        if sid.is_empty() {
            return SessionGate::Unmatched;
        }
        let mut saw_tab = false;
        let mut active = Vec::new();
        for (i, tab) in self.tabs.iter().enumerate() {
            if tab.slot != self.slot || tab.chat.id != sid {
                continue;
            }
            saw_tab = true;
            if tab.binding <= through
                && !self.opening_tab(tab.view_id)
                && fences_ok(&tab.chat, params, payload)
            {
                active.push(i);
            }
        }
        if !saw_tab {
            SessionGate::Unmatched
        } else if active.is_empty() {
            SessionGate::Rejected
        } else {
            SessionGate::Active(active)
        }
    }

    fn session_on_screen(&self, sid: &str) -> bool {
        let Some(selected) = self.tabs.get(self.selected) else {
            return false;
        };
        if selected.slot != self.slot {
            return false;
        }
        sid.is_empty() || selected.owns_session(sid)
    }

    fn claim_dedupe(&self, fence: &SlotEpoch, key: String) -> bool {
        with_inbox_mut(self, |inbox| {
            if inbox.dedupe.iter().any(|d| d.key == key) {
                return false;
            }
            if inbox.dedupe.len() >= MAX_DEDUPE_KEYS {
                inbox.dedupe.pop_front();
            }
            inbox.dedupe.push_back(DedupeEntry {
                fence: fence.clone(),
                key,
            });
            true
        })
    }

    fn push_upstream(
        &self,
        fence: SlotEpoch,
        kind: &'static str,
        params: &Value,
        payload: &Value,
        on_screen: Option<bool>,
        coalesce_duplicate: bool,
    ) {
        let mut env = Map::new();
        env.insert("type".into(), json!(kind));
        env.insert("slot".into(), json!(fence.slot));
        env.insert("profile".into(), json!(fence.profile));
        let sid = field(params, "session_id");
        if !sid.is_empty() {
            env.insert("session_id".into(), json!(sid));
        }
        let seq = params["seq"].as_u64().unwrap_or_default();
        if seq != 0 {
            env.insert("seq".into(), json!(seq));
        }
        let replay_epoch = field(params, "replay_epoch");
        if !replay_epoch.is_empty() {
            env.insert("replay_epoch".into(), json!(replay_epoch));
        }
        if params["replayed"] == true {
            env.insert("replayed".into(), json!(true));
        }
        if let Some(visible) = on_screen {
            env.insert("on_screen".into(), json!(visible));
        }
        env.insert("payload".into(), payload.clone());
        let body = Value::Object(env);
        with_inbox_mut(self, |inbox| {
            if coalesce_duplicate
                && inbox.events.iter().any(|e| {
                    e.kind == kind && e.fence == fence && e.body["payload"] == body["payload"]
                })
            {
                return;
            }
            if inbox.events.len() >= MAX_EVENTS {
                inbox.events.pop_front();
            }
            inbox.events.push_back(QueuedEvent { fence, kind, body });
        });
    }

    /// Dispatches one incoming non-session/global `M-15` gateway notification on receipt.
    pub(in crate::core) fn upstream_event(&mut self, method: &str, params: &Value) {
        if self.pending_starts != 0 || self.phase != Phase::Online || method != "event" {
            return;
        }
        let Some(kind) = canonical_kind(field(params, "type")) else {
            return;
        };
        if !is_global_kind(kind) && !field(params, "session_id").is_empty() {
            return;
        }
        self.apply_upstream_event(kind, params, u64::MAX);
    }

    /// Dispatches one session-bound `M-15` notification at accepted dispatch,
    /// right before `route_frame` advances `Chat::seq` (including replayed early
    /// frames). Defers frames that `route_frame` is about to buffer.
    pub(in crate::core) fn note_upstream_frame(&mut self, event: &Event, through: u64) {
        if self.pending_starts != 0 || self.phase != Phase::Online {
            return;
        }
        let Event::Notification { method, params } = event else {
            return;
        };
        if method != "event" {
            return;
        }
        let Some(kind) = canonical_kind(field(params, "type")) else {
            return;
        };
        let sid = field(params, "session_id");
        if is_global_kind(kind) || sid.is_empty() || self.frame_will_buffer(sid, through) {
            return;
        }
        self.apply_upstream_event(kind, params, through);
    }

    fn apply_upstream_event(&mut self, kind: &'static str, params: &Value, through: u64) {
        let payload = &params["payload"];
        let fence = self.current_fence();
        // These belong to the installation, whichever agent they came through.
        if matches!(kind, "free_tier.challenge" | "onboarding.ended") {
            return self.push_upstream(fence, kind, params, payload, None, false);
        }
        if !self.in_scope(params) || !self.in_scope(payload) {
            return;
        }
        let sid = field(params, "session_id");
        match kind {
            "moa.progress" => {
                let (Some(done), Some(total)) = (
                    payload["refs_done"].as_u64(),
                    payload["refs_total"].as_u64(),
                ) else {
                    return;
                };
                let SessionGate::Active(tabs) = self.session_gate(sid, through, params, payload)
                else {
                    return;
                };
                let label = field(payload, "label").trim();
                let line = if label.is_empty() {
                    format!("◇ MoA refs {done}/{total}\n")
                } else {
                    format!("◇ MoA refs {done}/{total} — {label}\n")
                };
                for idx in tabs {
                    append_reasoning_chunk(&mut self.tabs[idx].chat, &line, done <= 1);
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "moa.phase" => {
                if field(payload, "phase").trim().is_empty() {
                    return;
                }
                let SessionGate::Active(tabs) = self.session_gate(sid, through, params, payload)
                else {
                    return;
                };
                if field(payload, "phase") == "aggregator" {
                    for idx in tabs {
                        append_reasoning_chunk(
                            &mut self.tabs[idx].chat,
                            "◇ MoA aggregating…\n",
                            false,
                        );
                    }
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "moa.reference" => {
                if !payload["text"].is_string() {
                    return;
                }
                let SessionGate::Active(tabs) = self.session_gate(sid, through, params, payload)
                else {
                    return;
                };
                let label = match field(payload, "label").trim() {
                    "" => "reference",
                    s => s,
                };
                let index = payload["index"].as_u64().filter(|&n| n > 0);
                let count = payload["count"].as_u64().filter(|&n| n > 0);
                let header = match (index, count) {
                    (Some(i), Some(c)) => format!("◇ Reference {i}/{c} — {label}"),
                    _ => format!("◇ Reference — {label}"),
                };
                let text = format!("{header}\n{}\n\n", field(payload, "text"));
                let replace = index.is_none_or(|i| i <= 1);
                for idx in tabs {
                    append_reasoning_chunk(&mut self.tabs[idx].chat, &text, replace);
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "moa.aggregating" => {
                if field(payload, "aggregator").trim().is_empty() {
                    return;
                }
                let gate = self.session_gate(sid, through, params, payload);
                if matches!(gate, SessionGate::Rejected)
                    || (!sid.is_empty() && matches!(gate, SessionGate::Unmatched))
                {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "browser.progress" => {
                let message = field(payload, "message").trim();
                let level = field(payload, "level").trim();
                if message.is_empty() || level.is_empty() {
                    return;
                }
                match self.session_gate(sid, through, params, payload) {
                    SessionGate::Rejected => return,
                    SessionGate::Active(tabs) => {
                        for idx in tabs {
                            self.tabs[idx].chat.status = message.to_owned();
                        }
                    }
                    SessionGate::Unmatched => {}
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "review.summary" => {
                let cleaned = field(payload, "text")
                    .trim()
                    .trim_start_matches(|c: char| !c.is_alphanumeric());
                if cleaned.is_empty() {
                    return;
                }
                let SessionGate::Active(tabs) = self.session_gate(sid, through, params, payload)
                else {
                    return;
                };
                let key = format!(
                    "review:{}:{sid}:{}:{}:{cleaned}",
                    fence.slot,
                    field(params, "replay_epoch"),
                    params["seq"].as_u64().unwrap_or_default()
                );
                if !self.claim_dedupe(&fence, key) {
                    return;
                }
                let row_text = format!("review:{cleaned}");
                for idx in tabs {
                    self.tabs[idx].chat.push("system", row_text.clone());
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "plugin.card" => {
                let plugin_id = field(payload, "plugin_id").trim();
                let card_id = field(payload, "card_id").trim();
                let text = field(payload, "text").trim();
                if plugin_id.is_empty() || card_id.is_empty() || text.is_empty() {
                    return;
                }
                let SessionGate::Active(tabs) = self.session_gate(sid, through, params, payload)
                else {
                    return;
                };
                let key = format!("plugin-card:{}:{sid}:{plugin_id}:{card_id}", fence.slot);
                if !self.claim_dedupe(&fence, key) {
                    return;
                }
                for idx in tabs {
                    self.tabs[idx].chat.push_live_card(payload);
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "display.install.log" => {
                let key = field(payload, "profile_key");
                if (!key.is_empty() && key != self.profile()) || !payload["line"].is_string() {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "display.install.done" => {
                let key = field(payload, "profile_key");
                let status = &payload["status"];
                if (!key.is_empty() && key != self.profile())
                    || !payload["code"].is_i64()
                    || !self.in_scope(status)
                {
                    return;
                }
                if payload["code"].as_i64() == Some(0) && status.is_object() {
                    let profile = self.profile().to_owned();
                    self.apply_display_status(&profile, status);
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "preview.open" => {
                if field(payload, "url").trim().is_empty()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                let visible = self.session_on_screen(sid);
                self.push_upstream(fence, kind, params, payload, Some(visible), false);
            }
            "preview.close" => {
                if matches!(
                    self.session_gate(sid, through, params, payload),
                    SessionGate::Rejected
                ) {
                    return;
                }
                let visible = self.session_on_screen(sid);
                self.push_upstream(fence, kind, params, payload, Some(visible), false);
            }
            "preview.restart.progress" | "preview.restart.complete" => {
                if field(payload, "task_id").trim().is_empty()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "pane.reveal" | "tip.show" => {
                let subject = if kind == "tip.show" {
                    "selector"
                } else {
                    "pane"
                };
                if field(payload, subject).trim().is_empty()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                let visible = self.session_on_screen(sid);
                self.push_upstream(fence, kind, params, payload, Some(visible), false);
            }
            "voice.interrupted" => {
                match self.session_gate(sid, through, params, payload) {
                    SessionGate::Rejected => return,
                    SessionGate::Active(tabs) => {
                        for idx in tabs {
                            crate::tts::note_turn_interrupted(self.tabs[idx].view_id);
                        }
                    }
                    SessionGate::Unmatched => {}
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "voice.partial" => {
                if !payload["text"].is_string()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "voice.status" => {
                if field(payload, "state").trim().is_empty()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "voice.transcript" => {
                if !payload.is_object()
                    || matches!(
                        self.session_gate(sid, through, params, payload),
                        SessionGate::Rejected
                    )
                {
                    return;
                }
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "setup.ready" => {
                self.push_upstream(fence, kind, params, payload, None, false);
            }
            "bot_relay.outbox.pending" => {
                self.push_upstream(fence, kind, params, payload, None, true);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "upstream_events_tests.rs"]
mod tests;
