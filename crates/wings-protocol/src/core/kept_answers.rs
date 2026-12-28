//! Three answers every opened chat needs, kept so that going back to a chat does not ask again:
//! what its model can do (`model.options`), what Enter does during a turn (`config.get busy`), and
//! its control state (`session.control.read`).
//!
//! The gateway pushes `model_catalog.changed`, so the first holds until then, or until the chat
//! has another model. The second has no event: it is read again for a running chat, after ten
//! minutes, and after anything sent from here that can change a setting. The third holds for the
//! same connection, sequence, and revision while idle, is updated by `session.control.update` and
//! control actions, and is dropped on reconnect, settings changes, or finished tools/turns.
use super::queue::BusyInputMode;
use super::status_stack::SessionControlSnapshot;
use super::{Client, Model, field};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const MAX_CHATS: usize = 64;
const BUSY_MODE_HOLDS: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub(super) enum KeptControl {
    Snapshot(Box<SessionControlSnapshot>),
    Unsupported,
}

#[derive(Default)]
struct Answers {
    options: Option<(Model, Value, Instant)>,
    busy_mode: Option<(BusyInputMode, Instant)>,
    control: Option<(u64, u64, KeptControl)>,
}

/// By connection and chat.
#[derive(Default)]
pub(super) struct KeptAnswers(HashMap<(u64, String), Answers>);

/// Whether a call can change a setting, here or through a command.
fn may_change_settings(method: &str) -> bool {
    matches!(
        method,
        "config.set" | "slash.exec" | "command.dispatch" | "session.mutate" | "cli.exec"
    ) || method.starts_with("provider.") && method != "provider.auth.status"
        || method.starts_with("model.") && method != "model.options"
}

impl KeptAnswers {
    pub(super) fn note_call(&mut self, method: &str) {
        if may_change_settings(method) {
            self.0.clear();
        }
    }

    /// The connection `slot` was made again: what its chats said may be old.
    pub(super) fn forget_slot(&mut self, slot: u64) {
        self.0.retain(|(of, _), _| *of != slot);
    }

    pub(super) fn forget(&mut self) {
        self.0.clear();
    }
}

impl Client {
    fn answers_key(&self) -> (u64, String) {
        (self.slot, self.chat.id.clone())
    }

    /// A question about this chat goes out. Its answer is kept only if nothing changed meanwhile:
    /// forgetting takes this mark with it.
    pub(super) fn will_keep_answer(&mut self) {
        let key = self.answers_key();
        let kept = &mut self.kept_answers.0;
        if kept.len() >= MAX_CHATS && !kept.contains_key(&key) {
            kept.clear();
        }
        kept.entry(key).or_default();
    }

    pub(super) fn keep_options(&mut self, model: &Model, v: &Value) {
        let key = self.answers_key();
        if let Some(answers) = self.kept_answers.0.get_mut(&key) {
            answers.options = Some((model.clone(), v.clone(), Instant::now()));
        }
    }

    pub(super) fn kept_options(&self) -> Option<Value> {
        self.dated_options().map(|(v, _)| v)
    }

    /// The kept answer, and when it was given.
    fn dated_options(&self) -> Option<(Value, Instant)> {
        let (model, v, at) = self
            .kept_answers
            .0
            .get(&self.answers_key())?
            .options
            .as_ref()?;
        (*model == self.chat.model).then(|| (v.clone(), *at))
    }

    pub(super) fn busy_input_receipt(&mut self, binding: u64, session: &str, v: &Value) {
        self.busy_input_receipt_impl(binding, session, v);
    }

    pub(super) fn busy_input_failed(&mut self, binding: u64, session: &str) {
        self.busy_input_failed_impl(binding, session);
    }

    /// The models as this chat sees them: its provider is not in the general list.
    pub(super) fn load_models_of_chat(&mut self) {
        let Some((mut v, at)) = self.dated_options() else {
            return self.load_models();
        };
        v["session_id"] = self.chat.id.clone().into();
        self.apply_models_catalog_for(0, &v);
        // Its readings are as old as the answer.
        self.picker_usage.catalog_at.insert(self.slot, at);
    }

    pub(super) fn keep_busy_mode(&mut self, mode: BusyInputMode) {
        let key = self.answers_key();
        if let Some(answers) = self.kept_answers.0.get_mut(&key) {
            answers.busy_mode = Some((mode, Instant::now()));
        }
    }

    pub(super) fn kept_busy_mode(&self) -> Option<BusyInputMode> {
        let (mode, at) = self.kept_answers.0.get(&self.answers_key())?.busy_mode?;
        (!self.chat.busy && at.elapsed() < BUSY_MODE_HOLDS).then_some(mode)
    }

    pub(super) fn keep_control(&mut self, control: KeptControl) {
        let (key, stamp) = (self.answers_key(), (self.chat.seq, self.chat.revision));
        if let Some(answers) = self.kept_answers.0.get_mut(&key) {
            answers.control = Some((stamp.0, stamp.1, control));
        }
    }

    pub(super) fn keep_control_now(&mut self, control: KeptControl) {
        if self.chat.id.is_empty() {
            return;
        }
        self.will_keep_answer();
        self.keep_control(control);
    }

    pub(super) fn kept_control(&self) -> Option<KeptControl> {
        if self.chat.busy || self.chat.id.is_empty() {
            return None;
        }
        let (seq, rev, control) = self
            .kept_answers
            .0
            .get(&self.answers_key())?
            .control
            .as_ref()?;
        (*seq == self.chat.seq && *rev == self.chat.revision).then(|| control.clone())
    }

    pub(super) fn forget_control(&mut self) {
        if let Some(answers) = self.kept_answers.0.get_mut(&self.answers_key()) {
            answers.control = None;
        }
    }

    pub(super) fn note_control_event(&mut self, params: &Value, completed: bool, tool: bool) {
        if matches!(
            field(params, "type"),
            "session.control.update" | "session.control.updated"
        ) {
            if let Some(snap) = self.chat.status_stack.control.snapshot.clone() {
                self.keep_control_now(KeptControl::Snapshot(Box::new(snap)));
            } else {
                self.forget_control();
            }
        } else if completed || (tool && !self.has_streaming_tool()) {
            self.forget_control();
        }
    }
}

#[cfg(test)]
#[path = "kept_answers_tests.rs"]
mod tests;
