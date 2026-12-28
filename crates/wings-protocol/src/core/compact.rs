//! Context meter command. The UI holds a render-time target, never a tab index.
//! Only the canonical owner's receipt and subsequent resume may change history.
use super::*;
#[cfg(test)]
mod tests;

pub const HINT: &str = "Summarize older context to make room. Continue in this same conversation.";
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactTarget {
    view: u64,
    binding: u64,
    profile: String,
    session: String,
    stored: String,
    subscription: String,
    revision: u64,
    generation: u64,
    stamp: uuid::Uuid,
    title: String,
}
impl CompactTarget {
    pub fn question(&self) -> String {
        if self.title.is_empty() {
            "Compress this chat into a summary?".into()
        } else {
            format!("Compress “{}” into a summary?", self.title)
        }
    }
    fn owns(&self, c: &Client) -> bool {
        c.phase == Phase::Online
            && self.view == c.view_id
            && self.profile == c.profile()
            && self.session == c.chat.id
            && self.stored == c.chat.stored
            && self.subscription == c.chat.subscription
    }
}
#[derive(Clone, Debug)]
pub struct CompactAction {
    pub busy: bool,
    pub pending: bool,
    pub unavailable: bool,
    pub target: Option<CompactTarget>,
}
impl Default for CompactAction {
    fn default() -> Self {
        Self {
            busy: false,
            pending: false,
            unavailable: true,
            target: None,
        }
    }
}
impl CompactAction {
    pub fn hint(&self) -> &'static str {
        if self.busy {
            "Finish or stop the current reply first"
        } else {
            HINT
        }
    }
    pub fn label(&self) -> &'static str {
        if self.pending {
            "Compacting…"
        } else {
            "Compact conversation"
        }
    }
}
#[derive(Default)]
pub(super) struct State {
    pub(super) title: String,
    pub(super) working: bool,
    /// The command that started it was answered before it was done.
    pub(super) deferred: bool,
    has_revision: bool,
    has_generation: bool,
    stamp: Option<uuid::Uuid>,
}
impl State {
    pub(super) fn retire(&mut self) {
        self.stamp = Some(uuid::Uuid::new_v4());
    }
    pub(super) fn info(&mut self, p: &Value) {
        self.has_revision |= p["revision"].as_u64().is_some();
        self.has_generation |= p["execution_generation"].as_u64().is_some();
        if p.get("title").is_some() {
            self.title = field(p, "title").trim().into();
        }
        if self.stamp.is_none()
            || matches!(
                field(p, "operation"),
                "model" | "reset" | "compress" | "rewind"
            )
        {
            self.retire();
        }
        if matches!(field(p, "operation"), "reset" | "compress") {
            self.working = false;
        }
    }
    pub(super) fn status(&mut self, p: &Value) {
        match field(p, "kind") {
            "compacting" | "compressing" => {
                self.working = true;
                self.retire();
            }
            "compacted" | "ready" => self.working = false,
            _ => {}
        }
    }
}
// Retain the exact CAS key across an uncertain delivery, including a redial.
// Never automatically replay the write. Only new, explicit consent may retry it.
pub(super) struct Attempt {
    profile: String,
    session: String,
    params: Value,
}
impl Client {
    pub fn compact_action(&self) -> CompactAction {
        let chat = &self.chat;
        let state = &chat.compaction;
        let busy = chat.busy || chat.queued > 0;
        let pending = self.phase == Phase::Online
            && (state.working
                || self.pending.values().any(|p| {
                    p.owner == Some(self.view_id)
                        && matches!(p.action, Action::Compact(_) | Action::CompactResume(_))
                }));
        let unavailable = chat.id.is_empty()
            || !state.has_revision
            || !state.has_generation
            || self.retry
            || self.phase != Phase::Online
            || (!pending && !busy && !self.idle());
        let target = state
            .stamp
            .filter(|_| !unavailable && !pending && !busy)
            .map(|stamp| CompactTarget {
                view: self.view_id,
                binding: self.binding,
                profile: self.profile().into(),
                session: chat.id.clone(),
                stored: chat.stored.clone(),
                subscription: chat.subscription.clone(),
                revision: chat.revision,
                generation: chat.generation,
                stamp,
                title: state.title.clone(),
            });
        CompactAction {
            busy,
            pending,
            unavailable,
            target,
        }
    }
    pub fn confirm_compact(&mut self, target: &CompactTarget) -> bool {
        if self.compact_action().target.as_ref() != Some(target) {
            return false;
        }
        self.chat.compaction.retire();
        self.error.clear();
        let params = self
            .last_compact
            .as_ref()
            .filter(|a| a.profile == target.profile && a.session == target.session)
            .map(|a| a.params.clone())
            .unwrap_or_else(|| {
                json!({
                    "session_id": target.session, "request_id": uuid(),
                    "operation": "compress", "payload": {},
                    "expected_revision": target.revision, "expected_generation": target.generation,
                })
            });
        let before = self.next_id;
        self.rpc(
            Action::Compact(Box::new(target.clone())),
            "session.mutate",
            params.clone(),
        );
        if self.phase != Phase::Online
            || self.next_id == before
            || !self.pending.contains_key(&self.next_id)
        {
            return false;
        }
        self.last_compact = Some(Attempt {
            profile: target.profile.clone(),
            session: target.session.clone(),
            params,
        });
        true
    }
    pub(super) fn compact_failure(&mut self, t: &CompactTarget, message: &str) {
        if !t.owns(self) || self.binding != t.binding {
            return;
        }
        self.chat.compaction.working = false;
        let unknown = message.ends_with("outcome unknown");
        if !unknown {
            self.last_compact = None;
        }
        let detail = match message {
            "session_busy" => "Finish or stop the current reply first.",
            "revision_conflict" | "stale_generation" | "not_found" => {
                "The chat changed. Reopen it and try again."
            }
            _ if unknown => "The outcome is unknown. Check the refreshed chat before retrying.",
            "" => "The gateway refused the request.",
            other => other,
        };
        if unknown {
            self.refresh_chat();
        }
        self.error = format!(
            "Could not compress the conversation: {}",
            self.redact(detail)
        );
    }
    pub(super) fn compact_receipt(&mut self, t: Box<CompactTarget>, v: &Value) {
        if !t.owns(self) || self.binding != t.binding {
            return;
        }
        if !self.in_scope(v)
            || !self.in_scope(&v["usage"])
            || !self.in_scope(&v["info"])
            || !self.in_scope(&v["info"]["usage"])
            || !self.in_scope(&v["summary"])
            || v["session_id"] != t.session
            || v["operation"] != "compress"
        {
            self.chat.compaction.working = false;
            self.error = "Could not verify the compression receipt. Reopen the chat.".into();
            return;
        }
        if v["status"] == "aborted" || v["summary"]["aborted"] == true {
            return self.compact_failure(&t, field(&v["summary"], "headline"));
        }
        let noop = v["status"] == "noop";
        if !noop
            && !(v["message_count"].is_u64()
                && v["revision"]
                    .as_u64()
                    .is_some_and(|r| r >= self.chat.revision)
                && v["execution_generation"]
                    .as_u64()
                    .is_some_and(|g| g >= self.chat.generation))
        {
            self.last_compact = None;
            self.chat.compaction.working = false;
            self.error = "Could not verify the compression result. Reopen the chat.".into();
            return;
        }
        self.last_compact = None;
        self.chat.compaction.working = false;
        // session.updated may have reached us first. Never count it twice or
        // adopt the physical compression tip as the logical conversation id.
        if !noop {
            self.chat.info(v);
        }
        self.history.invalidate();
        self.history.replace_all(!noop);
        self.resume_compacted(t);
    }
    /// Reattaches after a compress. The transcript is then read like that of any opened chat,
    /// one page over HTTP; only a gateway without paged history sends all of it here.
    fn resume_compacted(&mut self, t: Box<CompactTarget>) {
        let mut params = json!({"session_id": self.chat.id, "source": "desktop"});
        if self.request_paging() {
            params["omit_messages"] = json!(true);
        }
        self.rpc(Action::CompactResume(t), "session.resume", params);
    }
    pub(super) fn compact_resume_failed(&mut self, t: Box<CompactTarget>, message: &str) {
        if self.note_omit_refused(message) && t.owns(self) {
            return self.resume_compacted(t);
        }
        self.failed(
            Action::Resume,
            "Could not refresh after compression. Reopen the chat.",
        );
    }
    pub(super) fn compact_snapshot(&mut self, rpc: u64, t: &CompactTarget, v: Value) {
        if self.binding != rpc || !t.owns(self) {
            return;
        }
        if !self.in_scope(&v)
            || !self.in_scope(&v["usage"])
            || !self.in_scope(&v["info"])
            || !self.in_scope(&v["info"]["usage"])
            || v["session_id"] != t.session
            || v.get("stored_session_id").is_some_and(|id| id != &t.stored)
            || v["revision"]
                .as_u64()
                .is_none_or(|r| r < self.chat.revision)
            || v["execution_generation"]
                .as_u64()
                .is_none_or(|g| g < self.chat.generation)
            || !v["messages"].is_array()
            || field(&v, "subscription_id").is_empty()
        {
            return self.failed(
                Action::Resume,
                "Could not verify the refreshed conversation after compression.",
            );
        }
        self.receipt(rpc, Action::Resume, v);
    }
}
