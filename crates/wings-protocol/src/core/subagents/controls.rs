//! Inline subagent control RPCs (`subagent.steer`, `subagent.interrupt`, `subagent.tail`),
//! in-flight `subagent.list` snapshot revision gating, and per-chat control state.
//!
//! Matches Hermes Desktop's `status-stack/subagent-controls.tsx`,
//! `status-stack/subagent-transcript.tsx`, and `status-stack/use-subagent-snapshot.ts`.

use super::retire::{should_record_snapshot_detail, snapshot_child_id};
use super::{
    LiveWorkEntry, MAX_STREAM, MAX_SUBAGENTS, PREVIEW_MAX, RosterTask, SubagentProgress,
    SubagentStatus, as_status, bump_subagent_rev, compact, format_tool, id_of, now_ms,
    reconcile_subagent_snapshot_tracked, str_field, str_list, timeout_summary, u64_field,
};
use crate::core::chat::{array, field};
use crate::core::{Action, Client, Phase, Tab};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Maximum trailing UTF-8 bytes retained for a `subagent.tail` reply (16 KiB).
pub const SUBAGENT_TAIL_MAX_BYTES: usize = 16_384;

const MAX_SUBAGENT_CONTROL_ENTRIES: usize = 256;

/// Inline subagent control action that produced a [`SubagentControlFeedback`] entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentControlKind {
    /// A `subagent.steer` request.
    Steer,
    /// A `subagent.interrupt` request.
    Interrupt,
}

/// Semantic outcome of a `subagent.steer` or `subagent.interrupt` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentControlStatus {
    /// The RPC is currently in flight.
    Pending,
    /// The gateway confirmed `status == "queued"` for a steer request.
    Queued,
    /// The gateway confirmed `found == true` for an interrupt request.
    StopRequested,
    /// The gateway rejected the request or returned an error.
    Rejected,
}

/// Feedback recorded for the latest steer or interrupt RPC targeting one subagent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentControlFeedback {
    /// Whether the latest request was a steer or an interrupt.
    pub kind: SubagentControlKind,
    /// Semantic outcome for mapping to localized UI copy.
    pub status: SubagentControlStatus,
    /// True while the control RPC is still in flight.
    pub pending: bool,
    /// True when the request was rejected or failed.
    pub failed: bool,
    /// Redacted transport or gateway error detail, when the RPC returned an error.
    pub detail: Option<String>,
}

/// Bounded live transcript tail returned by `subagent.tail`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentTail {
    /// True when the gateway returned a readable live transcript.
    pub available: bool,
    /// Trailing transcript content capped to [`SUBAGENT_TAIL_MAX_BYTES`] UTF-8 bytes.
    pub text: String,
    /// True when either the gateway or local byte cap truncated earlier output.
    pub truncated: bool,
}

/// Kind of entry in a subagent's live activity stream (`store/subagents.ts:6`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubagentStreamKind {
    Tool,
    #[default]
    Progress,
    Thinking,
    Summary,
}

/// Structured entry in a subagent's live activity stream (`store/subagents.ts:8-13`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentStreamEntry {
    pub at_ms: i64,
    pub kind: SubagentStreamKind,
    pub is_error: bool,
    pub text: String,
}

/// Rich detail metadata and typed stream side-table for one subagent
/// (`store/subagents.ts:31-37`), stored on [`SubagentControlsState`] so callers
/// constructing [`SubagentProgress`] literals remain untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentDetail {
    pub tool_count: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub files_read: Vec<String>,
    pub files_written: Vec<String>,
    pub stream: Vec<SubagentStreamEntry>,
    pub updated_at_ms: i64,
}

/// Per-chat feedback, transcript tails, tail errors, and detail metadata for inline subagent controls.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentControlsState {
    /// Latest steer/interrupt feedback keyed by `subagent_id`.
    pub feedback: HashMap<String, SubagentControlFeedback>,
    /// Latest transcript tail keyed by `subagent_id`.
    pub tails: HashMap<String, SubagentTail>,
    /// Latest redacted `subagent.tail` RPC error message keyed by `subagent_id`,
    /// distinguishing RPC errors from backend-reported `available: false`.
    pub tail_errors: HashMap<String, String>,
    /// Rich detail side-table keyed by `subagent_id`.
    pub details: HashMap<String, SubagentDetail>,
    pub branches: super::SubagentBranches,
}

impl SubagentControlsState {
    /// Look up the latest control feedback for `subagent_id`.
    pub fn feedback(&self, subagent_id: &str) -> Option<&SubagentControlFeedback> {
        self.feedback.get(subagent_id)
    }

    /// Look up the latest transcript tail for `subagent_id`.
    pub fn tail(&self, subagent_id: &str) -> Option<&SubagentTail> {
        self.tails.get(subagent_id)
    }

    /// Look up the latest redacted `subagent.tail` RPC error for `subagent_id`.
    pub fn tail_error(&self, subagent_id: &str) -> Option<&str> {
        self.tail_errors.get(subagent_id).map(String::as_str)
    }

    /// Look up the rich detail metadata for `subagent_id`.
    pub fn detail(&self, subagent_id: &str) -> Option<&SubagentDetail> {
        self.details.get(subagent_id)
    }

    /// Clear all stored feedback, transcript tails, tail errors, and detail metadata.
    pub fn clear(&mut self) {
        self.feedback.clear();
        self.tails.clear();
        self.tail_errors.clear();
        self.details.clear();
    }

    /// Clear per-run feedback, tail, tail error, and detail when a subagent starts a new run.
    pub fn reset_subagent(&mut self, id: &str) {
        self.feedback.remove(id);
        self.tails.remove(id);
        self.tail_errors.remove(id);
        self.details.remove(id);
    }

    /// Drop detail entries whose subagent identifier is no longer in `subagents`.
    pub fn retain_subagents(&mut self, subagents: &[SubagentProgress]) {
        let ids: HashSet<&str> = subagents.iter().map(|s| s.id.as_str()).collect();
        self.details.retain(|id, _| ids.contains(id.as_str()));
    }

    /// Merge one live `subagent.*` event payload into the detail side-table
    /// (`store/subagents.ts:171-242`).
    pub fn record_detail_event(&mut self, payload: &Value, event_type: &str) {
        let id = id_of(payload);
        if id.trim().is_empty() {
            return;
        }
        let status = as_status(
            str_field(payload, "status"),
            event_type == "subagent.complete",
        );
        let mut entry = self.details.remove(&id).unwrap_or_default();
        merge_detail_payload(&mut entry, payload, event_type, status, now_ms(), false);
        insert_capped(&mut self.details, MAX_SUBAGENTS, id, entry, |_| false);
    }

    pub(in crate::core) fn record_list_snapshot(
        &mut self,
        children: &[Value],
        subagents: &[SubagentProgress],
        retired: &HashSet<String>,
    ) {
        let children = &children[..children.len().min(MAX_SUBAGENTS)];
        let subagents = &subagents[..subagents.len().min(MAX_SUBAGENTS)];
        let mut by_id: HashMap<&str, &SubagentProgress> = HashMap::with_capacity(subagents.len());
        for prog in subagents {
            by_id.entry(prog.id.as_str()).or_insert(prog);
        }
        self.details.retain(|id, _| by_id.contains_key(id.as_str()));
        for payload in children {
            let id = snapshot_child_id(payload);
            let Some(&prog) = by_id.get(id).filter(|s| !s.status.is_terminal()) else {
                continue;
            };
            if id.is_empty() || !should_record_snapshot_detail(retired, payload, prog) {
                continue;
            }
            let mut entry = self.details.remove(id).unwrap_or_default();
            let at = if entry.updated_at_ms > 0 {
                entry.updated_at_ms
            } else {
                prog.started_at_ms
            };
            merge_detail_payload(&mut entry, payload, "", prog.status, at, true);
            let last_tool = str_field(payload, "last_tool").trim();
            if entry.stream.is_empty() && !last_tool.is_empty() {
                push_stream_entry(
                    &mut entry.stream,
                    entry.updated_at_ms,
                    SubagentStreamKind::Tool,
                    false,
                    format_tool(last_tool, ""),
                );
            }
            insert_capped(
                &mut self.details,
                MAX_SUBAGENTS,
                id.to_owned(),
                entry,
                |_| false,
            );
        }
    }

    pub(in crate::core) fn clear_pending(&mut self) {
        self.feedback.retain(|_, entry| !entry.pending);
        self.tails.clear();
        self.tail_errors.clear();
    }

    pub(in crate::core) fn insert_feedback(
        &mut self,
        subagent_id: String,
        entry: SubagentControlFeedback,
    ) {
        insert_bounded(&mut self.feedback, subagent_id, entry, |f| f.pending);
    }

    pub(in crate::core) fn insert_tail(&mut self, subagent_id: String, tail: SubagentTail) {
        self.tail_errors.remove(&subagent_id);
        insert_bounded(&mut self.tails, subagent_id, tail, |_| false);
    }

    pub(in crate::core) fn record_tail_error(&mut self, subagent_id: String, error: String) {
        let keep_existing = self
            .tails
            .get(&subagent_id)
            .is_some_and(|tail| tail.available);
        if !keep_existing {
            insert_bounded(
                &mut self.tails,
                subagent_id.clone(),
                SubagentTail::default(),
                |_| false,
            );
        }
        insert_bounded(&mut self.tail_errors, subagent_id, error, |_| false);
    }
}

fn is_truthy_error(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::Array(_) | Value::Object(_)) => true,
        _ => false,
    }
}

fn non_empty<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.is_empty() { b } else { a }
}

fn push_stream_entry(
    stream: &mut Vec<SubagentStreamEntry>,
    at_ms: i64,
    kind: SubagentStreamKind,
    is_error: bool,
    text: String,
) {
    if text.is_empty()
        || stream
            .last()
            .is_some_and(|l| l.kind == kind && l.text == text && l.is_error == is_error)
    {
        return;
    }
    stream.push(SubagentStreamEntry {
        at_ms,
        kind,
        is_error,
        text,
    });
    if stream.len() > MAX_STREAM {
        stream.drain(0..(stream.len() - MAX_STREAM));
    }
}

fn append_typed_stream(
    out: &mut Vec<SubagentStreamEntry>,
    p: &Value,
    status: SubagentStatus,
    event_type: &str,
    at: i64,
) {
    use SubagentStreamKind as K;
    let err = is_truthy_error(p.get("error"));
    if let Some(tails) = p.get("output_tail").and_then(Value::as_array) {
        for item in tails {
            let (tool, prev) = (str_field(item, "tool"), str_field(item, "preview"));
            let is_err = item["is_error"] == true;
            let (k, t) = if tool.is_empty() {
                (K::Progress, compact(prev, PREVIEW_MAX))
            } else {
                (K::Tool, format_tool(tool, prev))
            };
            push_stream_entry(out, at, k, is_err, t);
        }
    }
    let (tool, raw_text) = (str_field(p, "tool_name"), str_field(p, "text"));
    let preview = non_empty(str_field(p, "tool_preview"), raw_text);
    let text = compact(non_empty(raw_text, preview), PREVIEW_MAX);
    if !tool.is_empty() {
        push_stream_entry(out, at, K::Tool, err, format_tool(tool, preview));
    }
    if event_type == "subagent.progress" {
        push_stream_entry(out, at, K::Progress, err, text.clone());
    }
    if event_type == "subagent.thinking" {
        push_stream_entry(out, at, K::Thinking, false, text);
    }
    if status.is_terminal() {
        let base = non_empty(str_field(p, "summary"), raw_text);
        let raw = if base.is_empty() {
            timeout_summary(p)
        } else {
            base.to_owned()
        };
        let failed = status == SubagentStatus::Failed;
        push_stream_entry(out, at, K::Summary, failed, compact(&raw, PREVIEW_MAX));
    }
}

fn merge_detail_payload(
    entry: &mut SubagentDetail,
    payload: &Value,
    event_type: &str,
    status: SubagentStatus,
    at_ms: i64,
    is_snapshot: bool,
) {
    entry.tool_count = u64_field(payload, "tool_count").or(entry.tool_count);
    entry.input_tokens = u64_field(payload, "input_tokens").or(entry.input_tokens);
    entry.output_tokens = u64_field(payload, "output_tokens").or(entry.output_tokens);
    let read = str_list(payload, "files_read");
    if !read.is_empty() {
        entry.files_read = read;
    }
    let written = str_list(payload, "files_written");
    if !written.is_empty() {
        entry.files_written = written;
    }
    append_typed_stream(&mut entry.stream, payload, status, event_type, at_ms);
    if !is_snapshot || entry.updated_at_ms <= 0 {
        entry.updated_at_ms = at_ms;
    }
}

fn insert_bounded<V>(
    map: &mut HashMap<String, V>,
    key: String,
    value: V,
    keep: impl Fn(&V) -> bool,
) {
    insert_capped(map, MAX_SUBAGENT_CONTROL_ENTRIES, key, value, keep);
}

fn insert_capped<V>(
    map: &mut HashMap<String, V>,
    limit: usize,
    key: String,
    value: V,
    keep: impl Fn(&V) -> bool,
) {
    if !map.contains_key(&key)
        && map.len() >= limit
        && let Some(victim) = map
            .iter()
            .find(|(_, v)| !keep(v))
            .or_else(|| map.iter().next())
            .map(|(k, _)| k.clone())
    {
        map.remove(&victim);
    }
    map.insert(key, value);
}

/// Return the trailing slice of `text` fitting within `max_bytes` bytes on a
/// UTF-8 scalar-value boundary, along with whether any leading bytes were dropped.
pub fn trailing_utf8_tail(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::core) enum SubagentRpcOp {
    Steer,
    Interrupt,
    Tail,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct SubagentRpc {
    pub(in crate::core) binding: u64,
    pub(in crate::core) session_id: String,
    pub(in crate::core) subagent_id: String,
    pub(in crate::core) op: SubagentRpcOp,
}

impl SubagentRpc {
    pub(in crate::core) fn is_read(&self) -> bool {
        matches!(self.op, SubagentRpcOp::Tail)
    }
}

impl Client {
    /// Send `subagent.steer` for one live child owned by `view_id`'s tab.
    ///
    /// Strictly routes through the tab's own slot, profile, `session_id`, and `binding`;
    /// never falls back to whichever gateway is currently active. Returns `true` when
    /// the RPC was queued onto the transport.
    pub fn steer_subagent(&mut self, view_id: u64, subagent_id: &str, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.send_subagent_rpc(
            view_id,
            subagent_id,
            SubagentRpcOp::Steer,
            "subagent.steer",
            Some(trimmed),
        )
    }

    /// Send `subagent.interrupt` for one live child owned by `view_id`'s tab.
    ///
    /// Strictly routes through the tab's own slot, profile, `session_id`, and `binding`;
    /// never falls back to whichever gateway is currently active. Returns `true` when
    /// the RPC was queued onto the transport.
    pub fn interrupt_subagent(&mut self, view_id: u64, subagent_id: &str) -> bool {
        self.send_subagent_rpc(
            view_id,
            subagent_id,
            SubagentRpcOp::Interrupt,
            "subagent.interrupt",
            None,
        )
    }

    /// Send `subagent.tail` for one live child owned by `view_id`'s tab.
    ///
    /// Deduplicates overlapping in-flight tail reads for the same `(view_id, binding, subagent_id)`
    /// and strictly routes through the tab's own slot, profile, and `session_id`. Returns `true`
    /// when the RPC was queued onto the transport.
    pub fn refresh_subagent_tail(&mut self, view_id: u64, subagent_id: &str) -> bool {
        self.send_subagent_rpc(
            view_id,
            subagent_id,
            SubagentRpcOp::Tail,
            "subagent.tail",
            None,
        )
    }

    fn send_subagent_rpc(
        &mut self,
        view_id: u64,
        subagent_id: &str,
        op: SubagentRpcOp,
        method: &'static str,
        text: Option<&str>,
    ) -> bool {
        let sub_id = subagent_id.trim();
        if sub_id.is_empty() {
            return false;
        }
        let Some(tab_ix) = self.index_of(view_id) else {
            return false;
        };
        let tab_profile = self.tabs[tab_ix].profile.clone();
        let sub_id = sub_id.to_owned();
        let text = text.map(str::to_owned);
        let is_read = matches!(op, SubagentRpcOp::Tail);
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            if c.phase != Phase::Online
                || c.profile() != tab_profile
                || c.opening_tab(view_id)
                || c.chat.id.is_empty()
                || c.retry
                || (!is_read && c.mail.read_only(c))
            {
                return;
            }
            let binding = c.binding;
            let sid = c.chat.id.clone();
            let view = c.view_id;
            let duplicate = c.pending.values().any(|p| {
                p.owner == Some(view)
                    && matches!(
                        &p.action,
                        Action::SubagentControl(r)
                            if r.binding == binding
                                && r.subagent_id == sub_id
                                && r.is_read() == is_read
                    )
            });
            if duplicate {
                return;
            }
            let params = match &text {
                Some(body) => json!({
                    "session_id": sid,
                    "subagent_id": sub_id,
                    "text": body,
                }),
                None => json!({
                    "session_id": sid,
                    "subagent_id": sub_id,
                }),
            };
            let rpc = SubagentRpc {
                binding,
                session_id: sid,
                subagent_id: sub_id.clone(),
                op,
            };
            if c.rpc_sent(Action::SubagentControl(rpc), method, params) {
                sent = true;
                let kind = match op {
                    SubagentRpcOp::Steer => Some(SubagentControlKind::Steer),
                    SubagentRpcOp::Interrupt => Some(SubagentControlKind::Interrupt),
                    SubagentRpcOp::Tail => None,
                };
                if let Some(kind) = kind {
                    c.chat.subagent_controls.insert_feedback(
                        sub_id,
                        SubagentControlFeedback {
                            kind,
                            status: SubagentControlStatus::Pending,
                            pending: true,
                            failed: false,
                            detail: None,
                        },
                    );
                }
            }
        });
        sent
    }

    pub(in crate::core) fn subagent_list_failed(&mut self, binding: u64) {
        if self.binding == binding {
            self.chat.subagent_list_failures = self.chat.subagent_list_failures.saturating_add(1);
        }
    }

    pub(in crate::core) fn subagent_list_receipt(&mut self, binding: u64, rev: u64, v: &Value) {
        if self.binding != binding || !self.in_scope(v) {
            return;
        }
        if v.get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|sid| sid != self.chat.id)
        {
            return;
        }
        self.chat.subagent_list_failures = 0;
        // Stored ends hold whatever the live children did meanwhile.
        let news = self.chat.delegations.record(array(&v["outcomes"]));
        if news {
            self.chat.changed();
        }
        if self.chat.subagent_rev != rev || !v["subagents"].is_array() {
            return;
        }
        let children = array(&v["subagents"]);
        let delegations = array(&v["delegations"]);
        let chat = &mut self.chat;
        for child in children {
            chat.delegations.keep_replaced(&chat.subagents, child);
        }
        let reset_ids = reconcile_subagent_snapshot_tracked(
            &mut chat.subagents,
            &mut chat.retired_subagents,
            Some(&mut chat.subagent_meta),
            children,
            delegations,
        );
        for id in &reset_ids {
            chat.subagent_controls.reset_subagent(id);
        }
        chat.subagent_controls.record_list_snapshot(
            children,
            &chat.subagents,
            &chat.retired_subagents,
        );
        bump_subagent_rev(&mut chat.subagent_rev);
    }

    pub(in crate::core) fn subagent_control_receipt(&mut self, rpc: SubagentRpc, v: &Value) {
        if self.binding != rpc.binding || self.chat.id != rpc.session_id || !self.in_scope(v) {
            return;
        }
        if v.get("subagent_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id != rpc.subagent_id)
        {
            return;
        }
        if v.get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|sid| sid != rpc.session_id)
        {
            return;
        }
        match rpc.op {
            SubagentRpcOp::Steer => {
                let ok = field(v, "status") == "queued";
                self.chat.subagent_controls.insert_feedback(
                    rpc.subagent_id,
                    SubagentControlFeedback {
                        kind: SubagentControlKind::Steer,
                        status: if ok {
                            SubagentControlStatus::Queued
                        } else {
                            SubagentControlStatus::Rejected
                        },
                        pending: false,
                        failed: !ok,
                        detail: None,
                    },
                );
            }
            SubagentRpcOp::Interrupt => {
                let ok = v["found"] == true;
                self.chat.subagent_controls.insert_feedback(
                    rpc.subagent_id,
                    SubagentControlFeedback {
                        kind: SubagentControlKind::Interrupt,
                        status: if ok {
                            SubagentControlStatus::StopRequested
                        } else {
                            SubagentControlStatus::Rejected
                        },
                        pending: false,
                        failed: !ok,
                        detail: None,
                    },
                );
            }
            SubagentRpcOp::Tail => {
                let available = v["available"] == true;
                let raw = v["text"].as_str().unwrap_or("");
                let (slice, local_truncated) = trailing_utf8_tail(raw, SUBAGENT_TAIL_MAX_BYTES);
                let truncated = v["truncated"] == true || local_truncated;
                self.chat.subagent_controls.insert_tail(
                    rpc.subagent_id,
                    SubagentTail {
                        available,
                        text: slice.to_owned(),
                        truncated,
                    },
                );
            }
        }
    }

    pub(in crate::core) fn subagent_control_failed(&mut self, rpc: SubagentRpc, message: &str) {
        if self.binding != rpc.binding || self.chat.id != rpc.session_id {
            return;
        }
        let kind = match rpc.op {
            SubagentRpcOp::Steer => SubagentControlKind::Steer,
            SubagentRpcOp::Interrupt => SubagentControlKind::Interrupt,
            SubagentRpcOp::Tail => {
                let detail = self.redact(message);
                self.chat
                    .subagent_controls
                    .record_tail_error(rpc.subagent_id, detail);
                return;
            }
        };
        let detail = self.redact(message);
        self.chat.subagent_controls.insert_feedback(
            rpc.subagent_id,
            SubagentControlFeedback {
                kind,
                status: SubagentControlStatus::Rejected,
                pending: false,
                failed: true,
                detail: (!detail.is_empty()).then_some(detail),
            },
        );
    }
}

pub(in crate::core) fn roster_entry_for_tab(client: &Client, tab: &Tab) -> Option<LiveWorkEntry> {
    if tab.chat.stored.is_empty() && tab.chat.id.is_empty() {
        return None;
    }
    let slot_maps = if tab.slot == client.slot {
        (client.profile() == tab.profile)
            .then_some((&client.session_extras, &client.live_work_roster))
    } else {
        client.parked.get(&tab.slot).and_then(|p| {
            p.connection
                .as_ref()
                .is_some_and(|c| c.profile == tab.profile)
                .then_some((&p.session_extras, &p.live_work_roster))
        })
    };
    let lineage = slot_maps
        .and_then(|(extras, _)| {
            [
                tab.chat.stored.as_str(),
                tab.chat.id.as_str(),
                tab.lookup.as_str(),
            ]
            .into_iter()
            .filter(|k| !k.is_empty())
            .find_map(|k| extras.get(k))
        })
        .map_or(&[][..], |e| e.lineage_ids.as_slice());
    if let Some(entry) =
        client.roster_for_aliases(&tab.profile, &tab.chat.id, &tab.chat.stored, lineage)
    {
        return Some(entry);
    }
    let (_, fallback) = slot_maps?;
    aggregate_roster_aliases(fallback, &tab.chat.id, &tab.chat.stored, lineage)
}

fn aggregate_roster_aliases(
    roster: &HashMap<String, LiveWorkEntry>,
    id: &str,
    durable_id: &str,
    lineage_ids: &[String],
) -> Option<LiveWorkEntry> {
    if roster.is_empty()
        || ![id, durable_id]
            .into_iter()
            .chain(lineage_ids.iter().map(String::as_str))
            .any(|a| !a.is_empty() && roster.contains_key(a))
    {
        return None;
    }
    let (mut seen, mut aliases) = (HashSet::new(), Vec::new());
    for a in [id, durable_id]
        .into_iter()
        .chain(lineage_ids.iter().map(String::as_str))
    {
        if !a.is_empty() && seen.insert(a) {
            aliases.push(a);
        }
    }
    let (mut total_sub, mut total_bg, mut found) = (0usize, 0usize, false);
    let (mut tasks, mut task_ids) = (Vec::<RosterTask>::new(), HashSet::new());
    for alias in aliases {
        if let Some(entry) = roster.get(alias) {
            found = true;
            total_sub = total_sub.saturating_add(entry.subagents);
            total_bg = total_bg.saturating_add(entry.background);
            for t in &entry.tasks {
                if task_ids.insert(t.id.clone()) {
                    tasks.push(t.clone());
                }
            }
        }
    }
    if !found {
        return None;
    }
    tasks.sort_by(|a, b| a.order().cmp(&b.order()));
    Some(LiveWorkEntry {
        subagents: total_sub.max(tasks.iter().filter(|t| t.status.is_live()).count()),
        background: total_bg,
        tasks,
    })
}
