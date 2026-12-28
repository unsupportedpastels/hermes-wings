//! A projection of one canonical gateway subscription, never an agent or policy owner.
pub mod agent_output;
#[cfg(test)]
mod ask_tests;
#[cfg(test)]
mod audit_tests;
mod failure;
pub(in crate::core) mod hidden_turn;
mod labels;
pub mod news;
pub(in crate::core) mod plugin_card;
pub mod prompt_suggestion;
pub mod provider_wait;
mod reduce;
pub mod saved_jobs;
mod split;
#[cfg(test)]
mod tests;
mod tool;
mod tool_index;
pub mod tool_progress;
mod turn_clock;
pub mod turn_facts;
pub mod types;
pub mod workspace_changes;
use super::*;
pub use labels::{ToolLabel, label_rows};
use std::collections::VecDeque;
use tool_index::{ToolIndex, row_sig};
pub use types::{
    BranchForkInfo, ErrorCardData, Model, Question, Row, RowContent, RowMedia, SearchHit, ToolData,
};
pub(in crate::core) use types::{array, field, pretty};
use types::{body, body_and_media, generated_image_from_value};

pub(super) const MAX_QUESTIONS: usize = 1_024;

#[derive(Default)]
pub struct Chat {
    /// When the gateway last published an event for this chat.
    pub heard: Option<std::time::Instant>,
    pub(in crate::core) metrics: status::Status,
    pub(in crate::core) compaction: compact::State,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub server_version: Option<String>,
    pub host: super::host_build::HostBuild,
    pub billing_block: Option<BillingBlock>,
    pub news: news::News,
    pub id: String,
    pub(in crate::core) yolo: slash_exec::YoloState,
    pub stored: String,
    pub subscription: String,
    pub title: String,
    pub model: Model,
    pub(in crate::core) effort: Option<&'static str>,
    pub(in crate::core) effort_caps: Option<[bool; 9]>,
    pub(in crate::core) effort_wire: Option<&'static str>,
    pub(in crate::core) fast_mode: bool,
    pub(in crate::core) service_tier: String,
    pub generation: u64,
    pub revision: u64,
    pub busy: bool,
    pub hold_supported: bool,
    pub queue_held: bool,
    pub status: String,
    pub provider_wait: String,
    pub prompt_suggestion: prompt_suggestion::PromptSuggestionTrack,
    pub rows: Vec<Row>,
    pub subagents: Vec<subagents::SubagentProgress>,
    pub(in crate::core) retired_subagents: std::collections::HashSet<String>,
    pub(in crate::core) subagent_meta: HashMap<String, subagents::SubagentRunMeta>,
    /// How the tasks ended that are no longer in `subagents`.
    pub delegations: subagents::DelegationHistory,
    /// Monotonic counter incremented when live subagents are mutated or reconciled.
    pub subagent_rev: u64,
    /// Per-chat feedback and transcript tails for inline subagent controls.
    pub subagent_controls: subagents::SubagentControlsState,
    pub status_stack: status_stack::StatusStack,
    pub process_refresh_needed: bool,
    pub workspace_changes: workspace_changes::WorkspaceChanges,
    pub agent_output: agent_output::AgentOutput,
    pub subagent_list_failures: u8,
    last_output_probe: HashMap<String, std::time::Instant>,
    /// Per-view row version, independent of model revision and replay seq.
    pub timeline_revision: u64,
    pub questions: VecDeque<Question>,
    /// Interactive tool cards' gateway state (core/tool_cards.rs).
    pub cards: crate::core::tool_cards::Cards,
    pub epoch: String,
    pub seq: u64,
    pub queued: usize,
    pub admission: String,
    pub submission: String,
    pub queued_submission: bool,
    completed: String,
    pub active_user: Option<usize>,
    /// The stored prompt of this turn has more than is shown: read it when the turn ends.
    pub(in crate::core) prompt_deferred: bool,
    pub stream: Option<usize>,
    turn: String,
    segment: u64,
    /// Text of this turn that a tool call ended before the gateway sealed it.
    cut_text: String,
    offset: u64,
    pub(in crate::core) reasoning: Option<usize>,
    reasoning_started: Option<std::time::Instant>,
    turn_started: Option<std::time::Instant>,
    reported_start: Option<turn_clock::ReportedStart>,
    /// How long recent turns took, by the key of their prompt.
    pub(in crate::core) turn_times: Vec<(u64, u64)>,
    /// The turn was stopped only to go on by itself (`message.complete` with `paused`).
    paused_at: Option<std::time::Instant>,
    /// When this client first saw the running turn, whoever started it.
    pub(in crate::core) watched_since: Option<std::time::Instant>,
    drafting_tool: Option<(String, std::time::Instant)>,
    pub tool_progress: tool_progress::ToolProgressMap,
    boundary: hidden_turn::TurnBoundary,
    /// Key of the error row owned by the current turn, until the next turn starts.
    failed_row: Option<u64>,
    tools: ToolIndex,
    pub(in crate::core) hidden_ids: VecDeque<String>,
    pub(in crate::core) snapshot_started: Option<(queue::SnapshotFence, Vec<Value>)>,
}
/// `display_reasoning`, else `reasoning`, `reasoning_content`, or readable
/// `reasoning_details` `text`/`summary` carriers.
fn history_reasoning(m: &Value) -> String {
    for key in ["display_reasoning", "reasoning", "reasoning_content"] {
        if let Some(s) = m[key].as_str().filter(|s| !s.trim().is_empty()) {
            return s.to_owned();
        }
    }
    let details = match &m["reasoning_details"] {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::String(s.clone())),
        v => v.clone(),
    };
    if let Some(s) = details.as_str() {
        return s.to_owned();
    }
    let mut out = Vec::new();
    for item in array(&details) {
        for key in ["text", "summary"] {
            match &item[key] {
                Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
                Value::Array(parts) => {
                    for p in parts {
                        if let Some(s) = p["text"].as_str().filter(|s| !s.trim().is_empty()) {
                            out.push(s.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out.join("\n\n")
}
pub(super) fn parse_unix_ms(v: &Value) -> Option<i64> {
    let raw = v
        .as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let ms = if raw > 10_000_000_000.0 {
        raw
    } else {
        raw * 1000.0
    };
    if !ms.is_finite() || ms < 1.0 || ms >= (i64::MAX as f64) {
        return None;
    }
    Some(ms as i64)
}
pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
fn prompt_fields(p: &Value, generation: u64) -> Option<(&str, bool)> {
    let (kind, id) = (field(p, "kind"), field(p, "prompt_id"));
    let ok = matches!(kind, "approval" | "clarify")
        && !id.is_empty()
        && p["execution_generation"].as_u64() == Some(generation);
    ok.then_some((id, kind == "approval"))
}
fn new_question(id: Value, generation: Option<u64>, approval: bool, data: Value) -> Question {
    let answers = data["answers"].is_object().then(|| data["answers"].clone());
    Question {
        id,
        generation,
        approval,
        data,
        answer: String::new(),
        answers: answers.unwrap_or_else(|| json!({})),
        waiting: false,
    }
}
fn update_question(q: &mut Question, generation: Option<u64>, approval: bool, data: Value) -> bool {
    let mut changed = (q.generation, q.approval) != (generation, approval) || q.data != data;
    if data["answers"].is_object() {
        changed |= q.answers != data["answers"];
        q.answers = data["answers"].clone();
    }
    (q.generation, q.approval, q.data) = (generation, approval, data);
    changed
}
impl Chat {
    pub(in crate::core) fn replace_prefix(&mut self, remove: usize, rows: Vec<Row>) {
        let len = self.rows.len();
        let remove = remove.min(len);
        let added = rows.len();
        let had_reasoning = self.reasoning.is_some();
        for index in [&mut self.stream, &mut self.reasoning, &mut self.active_user] {
            *index = index
                .filter(|&i| i < len)
                .and_then(|i| i.checked_sub(remove))
                .and_then(|i| i.checked_add(added));
        }
        if had_reasoning && self.reasoning.is_none() {
            self.reasoning_started = None;
        }
        self.rows.splice(..remove, rows);
        self.tools.valid = false;
        self.drop_repeated_cards();
        self.changed();
    }
    /// Call after changing `rows` as a whole.
    pub(in crate::core) fn rows_replaced(&mut self) {
        self.tools.valid = false;
        self.changed();
    }
    pub(in crate::core) fn remove_row(&mut self, remove: usize) {
        let len = self.rows.len();
        if remove >= len {
            return;
        }
        let had_reasoning = self.reasoning.is_some();
        for index in [&mut self.stream, &mut self.reasoning, &mut self.active_user] {
            *index = match *index {
                Some(i) if i >= len || i == remove => None,
                Some(i) if i > remove => Some(i - 1),
                other => other,
            };
        }
        if had_reasoning && self.reasoning.is_none() {
            self.reasoning_started = None;
        }
        self.rows.remove(remove);
        self.tools.valid = false;
        self.changed();
    }
    pub fn snapshot(v: &Value) -> Self {
        let mut chat = Self {
            id: field(v, "session_id").into(),
            stored: field(v, "stored_session_id").into(),
            subscription: field(v, "subscription_id").into(),
            epoch: field(v, "replay_epoch").into(),
            seq: v["last_sequence"].as_u64().unwrap_or_default(),
            ..Default::default()
        };
        if chat.stored.is_empty() {
            chat.stored.clone_from(&chat.id)
        }
        let display = v.get("display_messages").filter(|x| x.is_array());
        let messages = display.unwrap_or(&v["messages"]);
        // Display rows omit results. Join shown calls in order: IDs repeat across turns.
        let mut results: HashMap<&str, VecDeque<&Value>> = HashMap::new();
        if display.is_some() {
            for raw in array(&v["messages"]) {
                let id = field(raw, "tool_call_id");
                if raw["role"] == "tool" && raw["display_kind"] != "hidden" && !id.is_empty() {
                    results.entry(id).or_default().push_back(&raw["content"]);
                }
            }
        }
        let mut hidden = hidden_turn::HiddenTurnTracker::default();
        let work: Vec<_> = array(messages).iter().map(hidden_turn::work_of).collect();
        let rows = array(messages).iter().zip(&work);
        let mut reads = tool_title::ReadCalls::default();
        for (index, m) in rows.map(|(m, w)| w.as_ref().unwrap_or(m)).enumerate() {
            if history::normalize::is_model_only(m) {
                continue;
            }
            if field(m, "display_kind") == "hidden" {
                hidden.observe_hidden(m, &mut chat.rows);
                continue;
            }
            if chat.push_stored_card(m) {
                continue;
            }
            let role = match field(m, "role") {
                "user" => "user",
                "assistant" => "assistant",
                "system"
                    if history::machine_notice::is_machine_notice(
                        field(m, "display_kind").trim(),
                    ) =>
                {
                    "system"
                }
                "tool" | "function" => "tool",
                "error" => "error",
                _ => continue,
            };
            let before = chat.rows.len();
            let mut emit_role = role;
            if role == "tool" {
                let raw = results
                    .get_mut(field(m, "tool_call_id"))
                    .and_then(VecDeque::pop_front);
                if let Some(content) = raw.filter(|v| !v.is_null() && m["content"].is_null()) {
                    let mut enriched = m.clone();
                    enriched["content"] = content.clone();
                    chat.tool(&enriched, true, true);
                } else {
                    chat.tool(m, true, true);
                }
            } else {
                let (mut text, media) = body_and_media(m);
                let notice = history::machine_notice::classify_message(role, m, Some(&text));
                // A stored assistant step keeps its reasoning beside its text and tool calls
                // (tui_gateway/session_history.py:275-279, :364-365); Desktop hydrates it as a
                // reasoning part ahead of the step's text (lib/chat-messages/hydration.ts:841-852),
                // so a reloaded turn interleaves Thought rows with tool rows as it did live.
                if role == "assistant" && notice.is_none() {
                    let reasoning = history_reasoning(m);
                    if !reasoning.trim().is_empty() {
                        let i = chat.push("reasoning", reasoning);
                        let ms = parse_unix_ms(&m["timestamp"]);
                        chat.rows[i].created_at_ms = ms;
                        chat.rows[i].created_at = ms.map(|t| t / 1000);
                    }
                }
                if let Some(ref n) = notice {
                    emit_role = "system";
                    text = n.text.clone();
                }
                let mut keep = !text.is_empty() || !media.is_empty();
                if chat.push_stored_failure(m) {
                    keep = false;
                }
                if keep {
                    let i = chat.push(emit_role, text);
                    let dur_id = m["row_id"].as_u64().or_else(|| m["id"].as_u64());
                    chat.rows[i].durable = dur_id;
                    chat.rows[i].durable_id = dur_id;
                    chat.rows[i].media = media;
                    if let Some(n) = notice {
                        chat.rows[i].display_kind = Some(n.kind.to_owned());
                        chat.rows[i].notice_detail = n.detail;
                        chat.rows[i].turn_uid = field(m, "message_uid").to_owned();
                    } else if emit_role == "assistant" {
                        history::machine_notice::extract_assistant_row_media(&mut chat.rows[i]);
                    } else if emit_role == "user" {
                        let legacy = history::internal_notification::is_legacy_process_notice(
                            role,
                            m,
                            &chat.rows[i].text,
                        );
                        chat.rows[i].legacy_process_notice = legacy;
                    }
                    let start_ms =
                        parse_unix_ms(&m["created_at"]).or_else(|| parse_unix_ms(&m["timestamp"]));
                    let end_ms = parse_unix_ms(&m["completed_at"]);
                    chat.rows[i].apply_message_metadata(m, start_ms, end_ms, emit_role == "user");
                }
            }
            if display.is_none() && !chat.id.is_empty() {
                reads.project(index, m, &mut chat.rows[before..]);
            }
            hidden.observe_message(emit_role, m, &mut chat.rows[before..]);
        }
        chat.snapshot_started = queue::detached_hold::state::collect_snapshot_started(v);
        chat.host.opened(&v["info"]);
        chat.apply_yolo_info(&v["info"]);
        // The outer running state owns the snapshot clock, even if info duplicates it.
        chat.apply_info(&v["info"], !v["running"].is_boolean());
        chat.info(v);
        if v["todo_state"].is_object() {
            chat.status_stack.apply_todo_event(
                None,
                None,
                Some(&v["todo_state"]),
                v["todo_state"]["revision"].as_u64(),
            );
        }
        if v["pending_connection"].is_object() {
            chat.cards.connection_frame(&v["pending_connection"], true);
        }
        if !chat.busy {
            chat.status_stack.on_turn_finished();
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for p in array(&v["prompts"]) {
            let Some((id, approval)) = prompt_fields(p, chat.generation) else {
                continue;
            };
            if let Some(&i) = seen.get(id) {
                update_question(
                    &mut chat.questions[i],
                    Some(chat.generation),
                    approval,
                    p.clone(),
                );
            } else if chat.questions.len() < MAX_QUESTIONS {
                seen.insert(id, chat.questions.len());
                let q = new_question(
                    p["prompt_id"].clone(),
                    Some(chat.generation),
                    approval,
                    p.clone(),
                );
                chat.questions.push_back(q);
            }
        }
        chat
    }
    pub(in crate::core) fn resume_stream(&mut self, previous: &Self) {
        if !self.admission.is_empty()
            && !previous.admission.is_empty()
            && self.admission != previous.admission
        {
            return;
        }
        let prev_stream = match previous.stream {
            Some(i) => match previous.rows.get(i) {
                Some(row) => Some(row),
                None => return,
            },
            None => None,
        };
        // Cursor and text are one state. Keeping only text would accept a
        // replayed prefix, a stale turn, or a previously sealed segment.
        self.turn.clone_from(&previous.turn);
        self.segment = previous.segment;
        self.offset = previous.offset;
        self.cut_text.clone_from(&previous.cut_text);
        self.resume_clock(previous);
        if let Some(row) = prev_stream {
            let j = self.push("assistant", row.text.clone());
            self.rows[j].key = row.key;
            self.rows[j].streaming = true;
            self.rows[j].after_hidden_prompt = row.after_hidden_prompt;
            self.tools.valid = false;
            self.stream = Some(j);
        } else if self.stream.is_none()
            && previous.reasoning.is_some_and(|i| i < previous.rows.len())
        {
            // `retain_history` runs after `resume_stream` and re-arms `self.reasoning`
            // from `previous`; if it does not, the next reasoning block resets this clock.
            self.reasoning_started = previous.reasoning_started;
        }
    }
    pub(in crate::core) fn changed(&mut self) {
        self.timeline_revision = self.timeline_revision.wrapping_add(1);
    }
    pub fn changed_cards(&mut self) {
        self.changed();
    }
    pub fn push(&mut self, role: &'static str, text: String) -> usize {
        self.changed();
        self.rows.push(Row::new(role, text));
        let idx = self.rows.len() - 1;
        self.tools.on_push(&self.rows, idx);
        idx
    }
    pub fn begin(&mut self, text: String, submission: String) {
        self.busy = true;
        self.turn_started = Some(std::time::Instant::now());
        self.reported_start = None;
        self.set_paused(false);
        self.metrics.start();
        self.compaction.retire();
        self.status = "Sending…".into();
        self.provider_wait.clear();
        self.clear_drafting_tool();
        self.submission = submission.clone();
        self.queued_submission = false;
        self.admission.clear();
        let idx = self.push("user", text);
        self.rows[idx].bind_submission_id(&submission);
        let now = now_ms();
        self.rows[idx].created_at_ms = Some(now);
        self.rows[idx].created_at = Some(now / 1000);
        self.active_user = Some(idx);
        self.boundary.arm(&self.rows);
        self.failed_row = None;
    }
    pub(in crate::core) fn record_hidden_id(&mut self, id: &str) {
        if id.is_empty() || self.hidden_ids.iter().any(|x| x == id) {
            return;
        }
        if self.hidden_ids.len() >= queue::detached_hold::state::MAX_CHAT_HIDDEN_IDS {
            self.hidden_ids.pop_front();
        }
        self.hidden_ids.push_back(id.to_owned());
    }
    fn is_hidden_pending_row(&self, row: &Value, admission: &str) -> bool {
        if row["display_kind"] == "hidden"
            || (!admission.is_empty() && self.hidden_ids.iter().any(|x| x == admission))
        {
            return true;
        }
        let input = ["input_id", "submission_id", "client_turn_id"]
            .into_iter()
            .map(|k| field(row, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        if !input.is_empty() {
            return self.hidden_ids.iter().any(|x| x == input);
        }
        !self.submission.is_empty()
            && self.hidden_ids.iter().any(|x| x == &self.submission)
            && !self.queued_submission
            && (self.admission.is_empty() || self.admission == admission)
    }
    /// Starts a turn for machine text without drawing a user row.
    pub(in crate::core) fn begin_hidden(&mut self, submission: String) {
        let tracked = submission.clone();
        self.begin(String::new(), submission);
        self.record_hidden_id(&tracked);
        if let Some(idx) = self.active_user.take() {
            self.remove_row(idx);
        }
        self.boundary.arm(&self.rows);
    }
    pub fn finish(&mut self) {
        self.changed();
        self.compaction.working = false;
        self.status_stack.on_turn_finished();
        self.metrics.finish();
        if !self.queued_submission && !self.queue_held && !self.hidden_ids.is_empty() {
            let (sub, adm) = (self.submission.as_str(), self.admission.as_str());
            self.hidden_ids
                .retain(|id| (sub.is_empty() || id != sub) && (adm.is_empty() || id != adm));
        }
        self.busy = false;
        self.queued_submission = false;
        self.status.clear();
        self.provider_wait.clear();
        self.stream = None;
        self.reasoning = None;
        self.reasoning_started = None;
        (self.turn_started, self.watched_since, self.reported_start) = (None, None, None);
        self.clear_drafting_tool();
        self.active_user = None;
        self.questions.retain(|q| q.generation.is_none());
        for row in self.rows.iter_mut() {
            if row.streaming {
                row.streaming = false;
                if matches!(row.role, "assistant" | "model") {
                    history::machine_notice::extract_assistant_row_media(row);
                } else if let Some(tool) = row.tool.as_mut() {
                    tool.unanswered = tool.result_json.is_none();
                }
            }
        }
        self.tools.clear_streaming();
        self.turn.clear();
        self.offset = 0;
        self.segment = 0;
        self.cut_text.clear();
        self.submission.clear();
        self.admission.clear();
        self.boundary.clear();
    }
    pub(super) fn advance(&mut self, generation: u64) {
        self.generation = generation;
        self.questions
            .retain(|q| q.generation.is_none_or(|g| g == generation));
    }
    pub fn info(&mut self, p: &Value) {
        self.apply_info(p, true);
    }
    fn apply_info(&mut self, p: &Value, read_clock: bool) {
        let next_gen = p["execution_generation"].as_u64();
        if next_gen.is_some_and(|g| g < self.generation) {
            return;
        }
        let next_rev = p["revision"].as_u64();
        if next_rev.is_some_and(|r| r < self.revision) {
            return;
        }
        if let Some(g) = next_gen {
            self.advance(g);
        }
        if let Some(r) = next_rev {
            self.revision = r;
        }
        if let Some(cwd) = p.get("cwd") {
            self.cwd = cwd.as_str().map(str::to_owned);
        }
        if let Some(branch) = p.get("branch") {
            self.branch = branch
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        self.host.changed(p);
        if let Some(version) = p.get("version") {
            self.server_version = version
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if !field(p, "title").is_empty() {
            self.title = field(p, "title").to_owned()
        }
        let mut changed = false;
        if !field(p, "model").is_empty() {
            let mut model = Model::read(p);
            if model.model == self.model.model && model.provider.is_empty() {
                model.provider.clone_from(&self.model.provider);
            }
            if self.model != model {
                changed = true;
                self.effort_caps = None;
                self.effort = None;
                self.effort_wire = None;
            }
            self.model = model;
        }
        self.compaction.info(p);
        self.metrics.info(p, changed, &self.model);
        let wire_field = p.get("reasoning_effort_wire").and_then(Value::as_str);
        if let Some(raw) = p.get("reasoning_effort").and_then(Value::as_str) {
            let chosen = effort::level(raw);
            if chosen != self.effort {
                self.effort = chosen;
                self.effort_wire = None;
            }
        } else if p["operation"] == "reasoning"
            || p["operation"] == "model" && p.get("effort").is_some()
        {
            let chosen = effort::level(field(p, "effort"));
            if chosen != self.effort {
                self.effort = chosen;
                self.effort_wire = None;
            }
        }
        if let Some(wire) = wire_field {
            self.effort_wire = effort::level(wire);
        }
        if let Some(fast) = p.get("fast").and_then(Value::as_bool) {
            self.fast_mode = fast;
        }
        if let Some(tier) = p.get("service_tier").and_then(Value::as_str) {
            self.service_tier = tier.to_owned();
        }
        if let Some(held) = p["queue_held"].as_bool() {
            self.hold_supported = true;
            self.queue_held = held;
        }
        if p["pending"].is_array() {
            let rows = array(&p["pending"]);
            self.queued = rows.iter().filter(|x| x["status"] == "queued").count();
            if let Some(row) = rows
                .iter()
                .find(|x| x["status"] == "started" && x["steering"] != true)
                .or_else(|| rows.iter().find(|x| x["status"] == "started"))
            {
                let a = field(row, "admission_id");
                let hidden = self.is_hidden_pending_row(row, a);
                if !a.is_empty() {
                    if hidden {
                        self.record_hidden_id(a);
                    }
                    self.admission = a.to_owned();
                    self.queued_submission = false;
                }
                if !hidden {
                    history::machine_notice::apply_pending_started(self, row);
                }
            }
        }
        self.apply_running(p, read_clock);
    }
    pub fn ask(&mut self, id: Value, generation: Option<u64>, approval: bool, data: Value) {
        if id.is_null() {
            return;
        }
        if let Some(q) = self.questions.iter_mut().find(|q| q.id == id) {
            let allow = generation.is_some() || q.generation.is_none();
            if allow && update_question(q, generation, approval, data) {
                self.changed();
            }
        } else if self.questions.len() < MAX_QUESTIONS {
            let q = new_question(id, generation, approval, data);
            self.questions.push_back(q);
        }
    }
    pub fn prompt(&mut self, p: &Value) {
        if let Some((id, approval)) = prompt_fields(p, self.generation)
            && (self.questions.len() < MAX_QUESTIONS
                || self.questions.iter().any(|q| q.id.as_str() == Some(id)))
        {
            let (pid, g) = (p["prompt_id"].clone(), Some(self.generation));
            self.ask(pid, g, approval, p.clone());
        }
    }
    /// True while the gateway reports that context compaction is in progress.
    pub fn compacting(&self) -> bool {
        self.compaction.working
    }
    /// Tool name and start timestamp while the model streams a tool call's arguments.
    pub fn drafting_tool(&self) -> Option<(&str, std::time::Instant)> {
        self.drafting_tool
            .as_ref()
            .map(|(name, since)| (name.as_str(), *since))
    }
    pub(in crate::core) fn clear_drafting_tool(&mut self) {
        self.drafting_tool = None;
        self.tool_progress.clear();
    }
    pub(super) fn clear_draft_if_superseded(&mut self, kind: &str) {
        if matches!(
            kind,
            "error"
                | "message.complete"
                | "message.delta"
                | "message.interim"
                | "message.start"
                | "reasoning.available"
                | "reasoning.delta"
                | "thinking.delta"
                | "tool.complete"
                | "tool.start"
        ) {
            self.drafting_tool = None;
        }
    }
    pub(super) fn note_tool_generating(&mut self, name: &str) {
        let name = name.trim();
        self.status = format!("Preparing {name}…");
        if name.is_empty() {
            self.drafting_tool = None;
        } else if self.drafting_tool.as_ref().is_none_or(|(n, _)| n != name) {
            self.drafting_tool = Some((name.to_owned(), std::time::Instant::now()));
        }
    }
    pub(in crate::core) fn prune_subagents(&mut self) {
        self.delegations.keep(&self.subagents);
        if subagents::prune_finished_subagents_tracked(
            &mut self.subagents,
            &mut self.retired_subagents,
            Some(&mut self.subagent_meta),
        ) {
            subagents::bump_subagent_rev(&mut self.subagent_rev);
            self.subagent_controls.retain_subagents(&self.subagents);
        }
    }
    pub(super) fn upsert_subagent_event(&mut self, payload: &Value, kind: &str) {
        // The end of a child is told once, also when a list has dropped its row meanwhile.
        let create = matches!(
            kind,
            "subagent.spawn_requested" | "subagent.start" | "subagent.complete"
        );
        self.delegations.keep_replaced(&self.subagents, payload);
        let outcome = subagents::upsert_subagent_tracked(
            &mut self.subagents,
            &mut self.retired_subagents,
            &mut self.subagent_meta,
            payload,
            create,
            kind,
        );
        if outcome.changed {
            subagents::bump_subagent_rev(&mut self.subagent_rev);
            if outcome.fresh_run {
                self.subagent_controls.reset_subagent(&outcome.id);
            }
            self.subagent_controls.record_detail_event(payload, kind);
        }
        if kind == "subagent.complete"
            && super::status_stack::is_terminal_subagent_status(field(payload, "status"))
        {
            self.process_refresh_needed = true;
        }
    }
    /// A tool call ends the reasoning segment before it: Desktop keeps each reasoning
    /// part as its own block, in event order with the tool parts (message-parts.tsx:380-445,
    /// keyed per block at :437-445), so the next reasoning delta opens a new row.
    pub(super) fn close_reasoning(&mut self) {
        if let Some(i) = self.reasoning.take() {
            let started = self.reasoning_started.take();
            if let Some(row) = self.rows.get_mut(i) {
                row.streaming = false;
                if let Some(started) = started {
                    row.duration_ms = Some(started.elapsed().as_millis() as u64);
                }
                self.changed();
            }
        }
    }
}
