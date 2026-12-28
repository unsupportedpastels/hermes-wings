//! Streaming chunk reduction, turn completion, and event ingestion for `Chat`.
use super::{Chat, body, failure, hidden_turn, now_ms, provider_wait};
use crate::core::*;
use std::time::{Duration, Instant};

const OUTPUT_PROBE_COOLDOWN: Duration = Duration::from_secs(5);
const MAX_OUTPUT_PROBES: usize = 256;

impl Chat {
    pub(in crate::core) fn seal_active_stream(&mut self) {
        self.seal("");
    }
    /// Moves row `from` to the end while keeping `stream`/`reasoning`/`active_user`
    /// indices aligned (Desktop `use-prompt-actions/index.ts:1075`).
    pub(in crate::core) fn move_row_to_end(&mut self, from: usize) {
        let len = self.rows.len();
        if from + 1 >= len {
            return;
        }
        let last = len - 1;
        for index in [&mut self.stream, &mut self.reasoning, &mut self.active_user] {
            *index = match *index {
                Some(i) if i >= len => None,
                Some(i) if i == from => Some(last),
                Some(i) if i > from => Some(i - 1),
                other => other,
            };
        }
        let row = self.rows.remove(from);
        self.rows.push(row);
        self.tools.valid = false;
        self.changed();
    }
    pub(super) fn seal(&mut self, text: &str) {
        if let Some(i) = self.stream.take()
            && let Some(row) = self.rows.get_mut(i)
        {
            row.streaming = false;
            if !text.is_empty() {
                row.text = text.to_owned();
            }
            if matches!(row.role, "assistant" | "model") {
                history::machine_notice::extract_assistant_row_media(row);
            }
            self.changed();
        } else if !text.is_empty() {
            let i = self.push_turn_row("assistant", text.into());
            history::machine_notice::extract_assistant_row_media(&mut self.rows[i]);
        }
        self.offset = 0;
    }
    fn chunk(&mut self, p: &Value, interim: bool) {
        let turn = field(p, "turn_id");
        if !turn.is_empty() && !self.turn.is_empty() && self.turn != turn {
            return;
        }
        if let Some(segment) = p["segment"].as_u64() {
            if segment < self.segment {
                return;
            }
            if segment > self.segment {
                self.seal("");
                self.segment = segment;
            }
        }
        let text = field(p, "text");
        if interim {
            if !text.is_empty() || self.stream.is_some() {
                self.close_reasoning();
            }
            self.seal(text);
            self.segment = self.segment.saturating_add(1);
            self.cut_text.clear();
            return;
        }
        if text.is_empty() {
            return;
        }
        let offset = p["offset"].as_u64().unwrap_or(self.offset);
        if offset < self.offset {
            return;
        }
        self.offset = offset.saturating_add(text.encode_utf16().count() as u64);
        if !self.busy {
            self.metrics.start();
            self.watched_since
                .get_or_insert_with(std::time::Instant::now);
        }
        self.busy = true;
        self.queued_submission = false;
        self.status.clear();
        self.close_reasoning();
        self.split_at_tool();
        let i = match self.stream {
            Some(i) if i < self.rows.len() => i,
            _ => self.push_turn_row("assistant", String::new()),
        };
        self.stream = Some(i);
        if let Some(tail) = commands::redact::cap_delta(self.rows[i].text.len(), text) {
            self.changed();
            self.rows[i].append_stream(tail);
        }
    }
    fn complete(&mut self, p: &Value, admission: &str) -> bool {
        if !admission.is_empty()
            && (admission == self.completed
                || (!self.admission.is_empty() && admission != self.admission))
        {
            return false;
        }
        let usage_window = field(&p["error_surface"], "code") == "usage_window";
        if !usage_window
            && let Some(block) = BillingBlock::parse(&p["billing"])
                .or_else(|| BillingBlock::parse(&p["billing_block"]))
        {
            self.billing_block = Some(block);
        }
        let text = self.own_answer(body(p));
        let last_turn_assistant =
            hidden_turn::last_turn_assistant_idx(&self.rows, &self.boundary, false)
                .map(|i| &self.rows[i]);
        let has_assistant = last_turn_assistant.is_some();
        let already_shown = (p["response_reused"] == true
            || (p["response_previewed"] == true && has_assistant)
            || (self.stream.is_none()
                && !text.is_empty()
                && last_turn_assistant.is_some_and(|r| {
                    r.durable.is_some()
                        && history::machine_notice::assistant_text_matches_row(r, &text)
                })))
            && p["response_transformed"] != true;
        let sealed_stream = self.stream.filter(|&i| i < self.rows.len());
        let failed = failure::is_failure(p);
        if failed {
            self.settle_failed_text(p, &text);
        } else if !already_shown || self.stream.is_some() {
            self.seal(&text)
        }
        self.note_turn_time(p["duration_ms"].as_u64());
        let elapsed_ms = p["duration_ms"].as_u64().or_else(|| {
            self.turn_started
                .take()
                .map(|t| t.elapsed().as_millis() as u64)
        });
        let now = now_ms();
        let target = match sealed_stream {
            Some(i) if matches!(self.rows[i].role, "assistant" | "model") => {
                Some(&mut self.rows[i])
            }
            _ => hidden_turn::last_turn_assistant_idx(&self.rows, &self.boundary, true)
                .map(|i| &mut self.rows[i]),
        };
        if let Some(last) = target {
            if !last.streaming && matches!(last.role, "assistant" | "model") {
                history::machine_notice::extract_assistant_row_media(last);
            }
            if last.created_at.is_none() {
                last.created_at = Some(now / 1000);
            }
            if last.created_at_ms.is_none() {
                last.created_at_ms = Some(now);
            }
            last.completed_at = Some(now / 1000);
            last.completed_at_ms = Some(now);
            if let Some(ms) = elapsed_ms {
                last.duration_ms = Some(ms);
            }
        }
        if failed {
            self.record_turn_failure(p, &text);
        } else if matches!(field(p, "status"), "interrupted" | "aborted" | "cancelled")
            || matches!(field(p, "outcome"), "cancelled" | "aborted")
        {
            for row in self.rows.iter_mut().filter(|r| r.streaming) {
                if let Some(tool) = row.tool.as_mut() {
                    tool.interrupted = true;
                }
            }
            // Stopped before anything was drawn: there is no reply to mark.
            if !hidden_turn::mark_stopped(&mut self.rows) && p["paused"] != true {
                self.push("system", "Stopped".into());
            }
        }
        if !field(p, "warning").is_empty() {
            self.push("system", field(p, "warning").into());
        }
        history::peer_prompt::note_complete(self, p);
        self.metrics.merge(p, &self.model, false);
        self.completed = admission.to_owned();
        self.finish();
        // A receipt ends this stretch even if we miss the next message.start.
        // Like turnRowsMeta, look for a stored row ID, not the complete flag.
        if array(&p["persisted_turn"]["row_ids"])
            .iter()
            .any(|id| id.as_f64().is_some_and(|n| n.fract() == 0.0))
        {
            self.boundary.arm(&self.rows);
        }
        self.set_paused(p["paused"] == true);
        self.prompt_suggestion.note_complete();
        true
    }
    /// True only for a newly accepted completion (used for unread badges).
    pub fn receive(&mut self, v: &Value) -> bool {
        let p = &v["payload"];
        let kind = field(v, "type");
        let seq = v["seq"].as_u64().unwrap_or_default();
        if seq != 0 && seq <= self.seq {
            return false;
        }
        self.seq = self.seq.max(seq);
        let g = v["execution_generation"]
            .as_u64()
            .or_else(|| p["execution_generation"].as_u64())
            .unwrap_or(self.generation);
        if g < self.generation {
            return false;
        }
        self.advance(g);
        // Desktop's session watchdog clock: the last state publish for this chat.
        self.heard = Some(std::time::Instant::now());
        let admission = v["admission_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| field(p, "admission_id"));
        if provider_wait::is_superseding_event(kind) {
            self.provider_wait.clear();
        }
        self.clear_draft_if_superseded(kind);
        match kind {
            "message.start" => {
                if (!self.turn.is_empty() && field(p, "turn_id") == self.turn)
                    || (!admission.is_empty() && admission == self.completed)
                {
                    return false;
                }
                self.billing_block = None;
                self.seal("");
                self.close_reasoning();
                self.prune_subagents();
                self.set_paused(false);
                self.watched_since.get_or_insert_with(Instant::now);
                self.busy = true;
                self.queued_submission = false;
                self.metrics.start();
                self.compaction.retire();
                self.prompt_suggestion.note_start(p);
                self.status = "Working…".to_owned();
                let reuse_active = self.admission.is_empty()
                    || admission.is_empty()
                    || self.admission == admission;
                self.admission = admission.to_owned();
                self.turn = field(p, "turn_id").to_owned();
                self.segment = 0;
                self.cut_text.clear();
                self.offset = 0;
                history::machine_notice::apply_live_start(self, p, reuse_active);
                history::peer_prompt::apply_start(self, p, reuse_active);
                self.boundary.arm(&self.rows);
                self.failed_row = None;
                self.tool_progress.unblock();
            }
            "message.delta" | "message.interim" => self.chunk(p, kind == "message.interim"),
            "message.complete" => return self.complete(p, admission),
            "reasoning.delta" | "reasoning.available" if !field(p, "text").is_empty() => {
                let i = match self.reasoning {
                    Some(i) if i < self.rows.len() => i,
                    _ => {
                        self.reasoning_started = Some(Instant::now());
                        self.push_turn_row("reasoning", String::new())
                    }
                };
                self.reasoning = Some(i);
                let rep = kind == "reasoning.available";
                let (txt, t0) = (field(p, "text"), self.reasoning_started);
                if commands::redact::append_reasoning(&mut self.rows[i], txt, rep, t0) {
                    self.changed();
                }
            }
            "tool.start" | "tool.complete" => {
                let is_complete = kind == "tool.complete";
                if is_complete {
                    self.tool_progress.remove_payload(p);
                } else {
                    self.tool_progress.unblock();
                }
                self.tool(p, is_complete, false);
                if is_complete {
                    self.workspace_changes.note_tool(p);
                    let tool_name = {
                        let name = field(p, "name");
                        if name.is_empty() {
                            field(p, "tool_name")
                        } else {
                            name
                        }
                    };
                    let inner_name = if tool_name == "tool_call" {
                        let args = if p["args"].is_object() {
                            &p["args"]
                        } else {
                            &p["arguments"]
                        };
                        args["calls"]
                            .as_array()
                            .and_then(|c| c.first())
                            .and_then(|c| c["name"].as_str())
                            .or_else(|| args["name"].as_str())
                            .unwrap_or("")
                    } else {
                        tool_name
                    };
                    if matches!(
                        inner_name,
                        "terminal" | "process" | "process_manage" | "delegate_task"
                    ) {
                        self.process_refresh_needed = true;
                    }
                }
            }
            "agent.terminal.output" => {
                let pid = ["process_id", "session_id", "id"]
                    .iter()
                    .map(|k| field(p, k))
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                self.agent_output.append(pid, field(p, "chunk"));
                if !pid.is_empty()
                    && !self.status_stack.background.iter().any(|b| b.id == pid)
                    && !self.status_stack.dismissed_background.contains(pid)
                {
                    let now = Instant::now();
                    let stale = self
                        .last_output_probe
                        .get(pid)
                        .is_none_or(|t| now.saturating_duration_since(*t) >= OUTPUT_PROBE_COOLDOWN);
                    if stale {
                        if !self.last_output_probe.contains_key(pid) {
                            self.last_output_probe.retain(|_, t| {
                                now.saturating_duration_since(*t) < OUTPUT_PROBE_COOLDOWN
                            });
                            if self.last_output_probe.len() >= MAX_OUTPUT_PROBES
                                && let Some(oldest) = self
                                    .last_output_probe
                                    .iter()
                                    .min_by_key(|(_, t)| **t)
                                    .map(|(k, _)| k.clone())
                            {
                                self.last_output_probe.remove(&oldest);
                            }
                        }
                        self.last_output_probe.insert(pid.to_owned(), now);
                        self.process_refresh_needed = true;
                    }
                }
            }
            "terminal.close" => {
                self.agent_output.close(field(p, "process_id"));
                self.process_refresh_needed = true;
            }
            "todo.updated" => {
                self.status_stack
                    .apply_todo_event(None, None, Some(p), p["revision"].as_u64());
            }
            "session.control.update" | "session.control.updated" => {
                self.status_stack.apply_control_snapshot(p);
            }
            "process.updated" | "background.updated" => {
                self.status_stack.apply_process_list(p);
            }
            "preview.artifact" => {
                let id = field(p, "id");
                let target = field(p, "target");
                let label = {
                    let l = field(p, "label");
                    if l.is_empty() { target } else { l }
                };
                self.status_stack.add_preview(
                    id.to_owned(),
                    label.to_owned(),
                    target.to_owned(),
                    field(p, "cwd").to_owned(),
                );
            }
            "subagent.spawn_requested"
            | "subagent.start"
            | "subagent.thinking"
            | "subagent.tool"
            | "subagent.progress"
            | "subagent.complete" => self.upsert_subagent_event(p, kind),
            "tool.progress" => {
                self.tool_progress.apply(p);
            }
            "tool.generating" => self.note_tool_generating(field(p, "name")),
            "approval.request" | "clarify.request" => self.prompt(p),
            "approval.settled" | "clarify.settled" => {
                self.questions.retain(|q| q.id != p["prompt_id"])
            }
            "request.cancel" => {
                self.cancel_question(p);
                self.cards.cancel(&p["id"]);
            }
            "connection.request" | "connection.update" => {
                self.cards.connection_frame(p, kind == "connection.request");
                self.changed();
            }
            "status.update" => {
                self.note_compression(p);
                self.note_schedule_outcome(p);
                if field(p, "kind") == "process" {
                    self.process_refresh_needed = true;
                }
            }
            "session.usage"
                if (admission.is_empty()
                    || self.admission.is_empty()
                    || self.admission == admission)
                    && p["execution_generation"]
                        .as_u64()
                        .is_none_or(|g| g >= self.generation)
                    && p["revision"].as_u64().is_none_or(|r| r >= self.revision) =>
            {
                self.metrics.merge(p, &self.model, true);
            }
            "session.updated" | "session.info" => self.info(p),
            "error" => {
                let surface = &p["error_surface"];
                let msg = [
                    field(p, "message"),
                    field(surface, "message"),
                    field(p, "error"),
                ]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("The turn failed.");
                let code = self.record_error_event(p, msg);
                if let Some(block) = BillingBlock::parse(&p["billing"])
                    .or_else(|| BillingBlock::parse(&p["billing_block"]))
                {
                    self.billing_block = Some(block);
                } else if code == "billing" {
                    let provider = [field(surface, "provider"), self.model.provider.as_str()]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap_or("nous");
                    self.billing_block = Some(BillingBlock {
                        provider: provider.to_owned(),
                        provider_label: provider.to_owned(),
                        is_nous: provider.eq_ignore_ascii_case("nous"),
                        message: msg.lines().next().unwrap_or("").trim().to_owned(),
                        billing_url: None,
                    });
                }
                self.finish()
            }
            "session.title" => {
                let title = field(p, "title").trim();
                if !title.is_empty() {
                    self.title = title.to_owned();
                }
            }
            "btw.complete" => {
                let text = field(p, "text").trim();
                if !text.is_empty() {
                    let q = field(p, "question").trim();
                    let tid = field(p, "task_id").trim();
                    let mut header = String::from("[btw");
                    if !q.is_empty() {
                        header.push_str(&format!(" \"{q}\""));
                    }
                    if !tid.is_empty() {
                        header.push_str(&format!(" ({tid})"));
                    }
                    header.push(']');
                    self.push("system", format!("{header}\n{text}"));
                }
            }
            "background.complete" => {
                let text = field(p, "text").trim();
                if !text.is_empty() {
                    let tid = field(p, "task_id").trim();
                    let msg = if tid.is_empty() {
                        text.to_owned()
                    } else {
                        format!("[bg {tid}]\n{text}")
                    };
                    self.push("system", msg);
                }
            }
            "thinking.delta" => {
                self.provider_wait = provider_wait::provider_wait_text(field(p, "text"));
                self.compaction.retire();
            }
            "prompt.suggestion" => self.prompt_suggestion.note_suggestion(p),
            "notice" => {
                self.push("system", field(p, "message").into());
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interim_saturates_segment_and_closes_active_reasoning() {
        let mut chat = Chat::default();
        chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "step 1"}}));
        assert_eq!(chat.reasoning, Some(0));
        chat.receive(&json!({
            "type": "message.interim",
            "payload": {"segment": u64::MAX, "text": "Checking…"}
        }));
        assert_eq!(chat.segment, u64::MAX);
        assert!(chat.reasoning.is_none());
        assert!(!chat.rows[0].streaming);
        assert_eq!(chat.rows[1].role, "assistant");
        assert_eq!(chat.rows[1].text, "Checking…");
        // Next reasoning delta opens a new block after the interim assistant row.
        chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "step 2"}}));
        assert_eq!(chat.rows.len(), 3);
        assert_eq!(chat.rows[0].text, "step 1");
        assert_eq!(chat.rows[2].text, "step 2");
        assert_eq!(chat.reasoning, Some(2));
    }
    #[test]
    fn message_start_preserves_billing_on_duplicate_and_seals_prior_stream() {
        let mut chat = Chat::default();
        chat.receive(&json!({
            "type": "message.complete",
            "payload": {
                "admission_id": "a1",
                "text": "done",
                "billing": {"provider": "nous", "message": "Out of credits"}
            }
        }));
        assert!(chat.billing_block.is_some());
        // Empty outer admission_id falls back to payload admission_id and is deduplicated.
        assert!(!chat.receive(&json!({
            "type": "message.start",
            "admission_id": "",
            "payload": {"admission_id": "a1", "turn_id": "t1"}
        })));
        assert!(chat.billing_block.is_some());
        chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t2"}}));
        assert!(chat.billing_block.is_none());
        chat.receive(&json!({"type": "message.delta", "payload": {"turn_id": "t2", "offset": 0, "text": "old"}}));
        chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "think-old"}}));
        // New turn seals leftover stream & reasoning instead of appending into them.
        chat.receive(&json!({"type": "message.start", "payload": {"turn_id": "t3"}}));
        assert!(chat.stream.is_none() && chat.reasoning.is_none());
        chat.receive(&json!({"type": "message.delta", "payload": {"turn_id": "t3", "offset": 0, "text": "new"}}));
        let texts: Vec<(&str, &str)> = chat
            .rows
            .iter()
            .map(|r| (r.role, r.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            vec![
                ("assistant", "done"),
                ("assistant", "old"),
                ("reasoning", "think-old"),
                ("assistant", "new"),
            ]
        );
    }

    #[test]
    fn complete_stops_at_user_boundary_clears_turn_started_and_guards_negative_resets_at() {
        let mut chat = Chat::default();
        chat.begin("first".into(), "sub1".into());
        chat.turn_started = Some(Instant::now() - Duration::from_secs(10));
        assert!(chat.receive(&json!({
            "type": "message.complete",
            "payload": {"admission_id": "a1", "text": "answer 1", "duration_ms": 250}
        })));
        let first_done_ms = chat.rows[1].completed_at_ms;
        assert_eq!(chat.rows[1].duration_ms, Some(250));
        assert!(chat.turn_started.is_none());

        // Turn 2 errors without producing an assistant row: must not touch turn 1's assistant row.
        chat.begin("second".into(), "sub2".into());
        assert!(chat.receive(&json!({
            "type": "message.complete",
            "payload": {
                "admission_id": "a2",
                "status": "error",
                "error": "boom",
                "duration_ms": 9_999,
                "resets_at": 1_700_000_000,
                "error_surface": {"resets_at": -5.0}
            }
        })));
        assert_eq!(chat.rows[1].duration_ms, Some(250));
        assert_eq!(chat.rows[1].completed_at_ms, first_done_ms);
        assert_eq!(
            chat.rows[3].error_card.as_ref().map(|c| c.error.as_str()),
            Some("boom")
        );
        assert!(chat.turn_started.is_none());
        // Interleaved steer user row after an active stream still stamps the just-sealed stream.
        chat.receive(&json!({"type": "message.delta", "payload": {"text": "partial"}}));
        let stream_idx = chat.stream.expect("stream");
        chat.push("user", "steer".into());
        assert!(chat.receive(&json!({
            "type": "message.complete",
            "payload": {"admission_id": "a3", "status": "aborted", "duration_ms": 77}
        })));
        assert_eq!(chat.rows[stream_idx].duration_ms, Some(77));

        // After finishing with explicit duration_ms, a remote turn without duration_ms gets None.
        chat.begin("third".into(), "sub3".into());
        chat.turn_started = Some(Instant::now() - Duration::from_secs(30));
        chat.finish();
        assert!(chat.receive(&json!({
            "type": "message.complete",
            "payload": {"admission_id": "a4", "text": "remote"}
        })));
        assert_eq!(chat.rows.last().and_then(|r| r.duration_ms), None);
    }

    #[test]
    fn oob_stream_and_reasoning_indices_do_not_panic_and_output_probe_is_bounded() {
        let mut chat = Chat {
            stream: Some(12),
            reasoning: Some(34),
            ..Default::default()
        };
        chat.receive(&json!({"type": "message.delta", "payload": {"text": "ok"}}));
        assert_eq!(chat.stream, Some(0));
        assert_eq!(chat.rows[0].text, "ok");

        chat.stream = Some(99);
        chat.seal_active_stream();
        assert!(chat.stream.is_none());

        chat.reasoning = Some(99);
        chat.receive(&json!({"type": "reasoning.delta", "payload": {"text": "r"}}));
        assert_eq!(chat.reasoning, Some(1));
        assert_eq!(chat.rows[1].text, "r");

        // Expired entries are pruned and total probe entries never exceed MAX_OUTPUT_PROBES.
        let expired = Instant::now() - OUTPUT_PROBE_COOLDOWN - Duration::from_secs(1);
        chat.last_output_probe.insert("stale-pid".into(), expired);
        for i in 0..(MAX_OUTPUT_PROBES + 32) {
            chat.receive(&json!({
                "type": "agent.terminal.output",
                "payload": {"process_id": format!("pid-{i}")}
            }));
        }
        assert!(!chat.last_output_probe.contains_key("stale-pid"));
        assert!(chat.last_output_probe.len() <= MAX_OUTPUT_PROBES);
    }

    #[test]
    fn prompts_and_ask_cap_at_max_questions_and_update_existing_ids() {
        let cap = super::super::MAX_QUESTIONS;
        let mk = |id: &str, g: u64, cmd: &str| json!({"kind":"approval","prompt_id":id,"execution_generation":g,"command":cmd});
        let mut prompts: Vec<Value> = (0..2_500).map(|i| mk(&format!("p-{i}"), 3, "ls")).collect();
        prompts.extend([
            mk("", 3, "blank"),
            mk("stale", 2, "old"),
            mk("p-0", 3, "upd-0"),
            json!({"kind":"clarify","prompt_id":"p-1023","execution_generation":3,"answers":{"a":"b"}}),
            mk("p-2000", 3, "dropped-upd"),
        ]);
        let snap = json!({"session_id":"s","execution_generation":3,"prompts":prompts});
        let mut c = Chat::snapshot(&snap);
        assert!(c.questions.len() == cap && c.questions[0].data["command"] == "upd-0");
        assert!(!c.questions[cap - 1].approval && c.questions[cap - 1].answers == json!({"a":"b"}));
        let bad = |q: &Question| matches!(q.id.as_str(), Some("p-1024" | "p-2000" | "stale" | ""));
        assert!(!c.questions.iter().any(bad));
        (c.questions[0].answer, c.questions[0].waiting) = ("draft".into(), true);
        c.ask(json!("p-over"), Some(3), true, json!({"command":"drop"}));
        c.ask(json!("p-0"), Some(3), true, json!({"command":"ask-0"}));
        c.receive(&json!({"type":"approval.request","payload":mk("p-live", 3, "drop")}));
        let cl =
            json!({"kind":"clarify","prompt_id":"p-1","execution_generation":3,"question":"q?"});
        c.receive(&json!({"type":"clarify.request","payload":cl}));
        assert!(c.questions.len() == cap && c.questions[0].data["command"] == "ask-0");
        assert!(c.questions[0].answer == "draft" && c.questions[0].waiting);
        assert_eq!(c.questions[1].data["question"], "q?");
        c.receive(&json!({"type":"approval.settled","payload":{"prompt_id":"p-2"}}));
        c.ask(Value::Null, Some(3), true, json!({}));
        assert_eq!(c.questions.len(), cap - 1);
        c.receive(&json!({"type":"approval.request","payload":mk("p-new", 3, "ok")}));
        assert!(c.questions.len() == cap && c.questions.back().unwrap().id == "p-new");
    }

    #[test]
    fn tool_burst_matches_by_id_empty_id_and_recovers_after_rows_clear() {
        let mut c = Chat::default();
        let st = |c: &mut Chat, id: &str, name: &str, ctx: &str| {
            c.receive(
                &json!({"type":"tool.start","payload":{"tool_id":id,"name":name,"context":ctx}}),
            );
        };
        let dn = |c: &mut Chat, id: &str, name: &str, ctx: &str, res: &str| {
            c.receive(&json!({"type":"tool.complete","payload":{"tool_id":id,"name":name,"context":ctx,"result":res}}));
        };
        for i in 0..2_000 {
            st(&mut c, &format!("t-{i}"), "terminal", "");
        }
        for i in (0..2_000).rev() {
            dn(&mut c, &format!("t-{i}"), "terminal", "", "ok");
        }
        assert!(
            c.rows.len() == 2_000 && c.rows.iter().all(|r| !r.streaming) && c.status.is_empty()
        );
        // Empty-ID matching prefers idless over keyed, summary over older, skips ambiguous nameless.
        st(&mut c, "k1", "terminal", "hit");
        st(&mut c, "", "terminal", "miss");
        dn(&mut c, "", "terminal", "hit", "1");
        assert!(c.rows[2_000].streaming && !c.rows[2_001].streaming);
        st(&mut c, "", "read_file", "");
        dn(&mut c, "", "", "", "lone-idless");
        assert!(c.rows[2_000].streaming && !c.rows[2_002].streaming);
        dn(&mut c, "", "", "", "lone-keyed");
        assert!(!c.rows[2_000].streaming && c.status.is_empty());
        st(&mut c, "a1", "terminal", "");
        st(&mut c, "a2", "read_file", "");
        dn(&mut c, "", "", "", "ambig");
        assert_eq!(c.rows.len(), 2_006);
        // Stale-index recovery: clear, same-len replace, replace_prefix+retain, truncate, flag flip.
        c.rows.clear();
        dn(&mut c, "a1", "terminal", "", "fresh");
        assert_eq!(c.rows.len(), 1);
        c.rows.clear();
        c.rows.push(Row::test("assistant", "keep-me"));
        dn(&mut c, "a1", "terminal", "", "after");
        assert!(c.rows.len() == 2 && c.rows[0].text == "keep-me");
        st(&mut c, "keep", "terminal", "");
        c.replace_prefix(0, vec![Row::test("user", "prefix")]);
        c.rows.retain(|r| r.tool_id == "keep");
        dn(&mut c, "keep", "terminal", "", "done");
        assert!(c.rows.len() == 1 && !c.rows[0].streaming);
        st(&mut c, "drop-t", "terminal", "");
        c.rows.truncate(1);
        dn(&mut c, "drop-t", "terminal", "", "new");
        assert!(c.rows.len() == 2 && c.rows[0].tool_id == "keep");
        c.rows.clear();
        st(&mut c, "f1", "terminal", "");
        c.rows[0].streaming = false;
        st(&mut c, "f1", "terminal", "");
        assert!(c.rows.len() == 2 && c.rows[1].streaming);
    }
}
