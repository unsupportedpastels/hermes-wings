//! Guarded model switches (Desktop `lib/guarded-model-switch.ts` and
//! `gateway-event/deferred-pick.ts`).
//!
//! The gateway refuses a costly, data-sharing or large-context target with
//! `confirmation_required` and a token, and writes nothing. It asks in the reply to an idle
//! pick, or in `session.updated` for a pick made during a turn. The question stays with its
//! chat until the user answers; only "Switch anyway" sends the same target back, once.
use super::new_chat_model::ModelChoice;
use super::*;

/// A model switch waiting for the user's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelAsk {
    /// The model named in the question.
    pub target: Model,
    pub token: String,
    /// The gateway's own warning. May be blank.
    pub message: String,
    /// The selection to send back, as the user made it (its reasoning level included).
    payload: Value,
    /// What was typed after `/model`, for a gateway that takes the text itself.
    typed: Option<String>,
    session: String,
    /// The chat's model when the gateway asked.
    committed: Model,
}

/// Why a switch did not apply, for the user to read once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelNotice {
    /// The agent whose chat this was.
    pub profile: String,
    /// The provider whose sign-in expired, when that is the reason.
    pub sign_in: Option<String>,
    /// May be blank.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelAnswer {
    /// The confirmed switch was sent.
    Sent,
    /// The current model stays.
    Kept,
    /// This question, or the model it would replace, is gone. Nothing was sent.
    Stale,
    /// The chat is not connected. The question stays.
    Offline,
}

/// One chat's guarded-switch state.
#[derive(Clone, Debug, Default)]
pub struct ModelSwitch {
    ask: Option<ModelAsk>,
    /// The request that carries the user's confirmation.
    resend: Option<u64>,
    notice: Option<ModelNotice>,
    /// The question is about a pick from the menu, which also counts for new chats.
    pub(in crate::core) from_menu: bool,
    /// A menu pick that waits for the end of a turn.
    pub(in crate::core) queued: Option<Model>,
}

fn payload_of(model: &Model) -> Value {
    let mut payload = json!({"model": model.model});
    if !model.provider.trim().is_empty() {
        payload["provider"] = json!(model.provider);
    }
    payload
}

pub(in crate::core) fn deferred_status(model: &str) -> String {
    format!("{model} applies from your next message")
}

/// A provider the chat has not learned yet does not make it another model.
fn same_model(a: &Model, b: &Model) -> bool {
    a.model == b.model
        && (a.provider == b.provider || a.provider.is_empty() || b.provider.is_empty())
}

impl Tab {
    pub fn has_pending_confirmation(&self) -> bool {
        self.pending_confirmation().is_some()
    }

    /// The question this chat is asking.
    pub fn pending_confirmation(&self) -> Option<&ModelAsk> {
        self.model_switch
            .ask
            .as_ref()
            .filter(|ask| ask.session == self.chat.id && !ask.session.is_empty())
    }

    /// Asks the user about `target`, replacing an older question.
    pub fn set_confirmation(&mut self, target: Model, token: String, message: String) {
        let payload = payload_of(&target);
        self.ask_model(target, token, message, payload);
    }

    fn ask_model(&mut self, target: Model, token: String, message: String, payload: Value) {
        self.model_switch.ask = Some(ModelAsk {
            target,
            token,
            message,
            payload,
            typed: None,
            session: self.chat.id.clone(),
            committed: self.chat.model.clone(),
        });
    }

    /// Drops the question, returning `true` if there was one.
    pub fn clear_confirmation(&mut self) -> bool {
        self.model_switch.ask.take().is_some()
    }

    fn model_failed(&mut self, text: String) {
        self.model_switch.notice = Some(ModelNotice {
            profile: self.profile.clone(),
            sign_in: None,
            text,
        });
    }

    /// The connection dropped. An unanswered question waits for it to return; a
    /// confirmation in flight has an unknown outcome and is never sent twice.
    pub(in crate::core) fn model_connection_lost(&mut self) {
        if self.model_switch.resend.take().is_some() {
            self.model_failed(String::new());
        }
    }
}

impl Client {
    /// Takes the notice of a switch that did not apply in `view`'s chat, or in any chat.
    pub fn take_model_notice(&mut self, view: Option<u64>) -> Option<ModelNotice> {
        self.tabs
            .iter_mut()
            .filter(|t| view.is_none_or(|v| v == t.view_id))
            .find_map(|t| t.model_switch.notice.take())
    }

    /// Answers the question `token` in `view`'s chat, whichever chat is selected.
    pub fn answer_model_ask(&mut self, view: u64, token: &str, accept: bool) -> ModelAnswer {
        let mut answer = ModelAnswer::Stale;
        if let Some(index) = self.index_of(view) {
            self.with_tab(index, |c| answer = c.answer_own_ask(token, accept));
        }
        answer
    }

    fn answer_own_ask(&mut self, token: &str, accept: bool) -> ModelAnswer {
        let Some(ask) = self.pending_confirmation().filter(|a| a.token == token) else {
            return ModelAnswer::Stale;
        };
        if !accept {
            self.clear_confirmation();
            return ModelAnswer::Kept;
        }
        let ask = ask.clone();
        if !ask.committed.model.is_empty() && !same_model(&ask.committed, &self.chat.model) {
            self.clear_confirmation();
            return ModelAnswer::Stale;
        }
        if self.phase != Phase::Online || self.opening() || self.retry || self.creating.is_some() {
            return ModelAnswer::Offline;
        }
        if let Some(value) = ask.typed {
            self.send_typed_model(value, true);
            return ModelAnswer::Sent;
        }
        let mut payload = ask.payload;
        payload["confirm"] = json!(ask.token);
        let from_menu = self.model_switch.from_menu;
        self.send_model(ask.target, payload);
        self.model_switch.resend = Some(self.next_id);
        if from_menu {
            self.expect_new_chat_pick(self.next_id);
        }
        ModelAnswer::Sent
    }

    /// Sends a pick for the open chat. It replaces any question still open.
    pub(in crate::core) fn send_model(&mut self, model: Model, payload: Value) {
        self.model_switch.ask = None;
        self.model_switch.resend = None;
        self.model_switch.from_menu = false;
        self.model_switch.queued = None;
        if self.chat.busy {
            self.chat.status = deferred_status(&model.model);
        }
        self.rpc(
            Action::Model(self.binding, model),
            "session.mutate",
            json!({
                "session_id":self.chat.id, "request_id":uuid(), "operation":"model",
                "expected_revision":self.chat.revision, "expected_generation":self.chat.generation,
                "payload":payload,
            }),
        );
    }

    pub(in crate::core) fn pick_model(&mut self, model: Model, confirm: Option<String>) {
        let mut payload = payload_of(&model);
        if let Some(token) = confirm.filter(|t| !t.trim().is_empty()) {
            payload["confirm"] = json!(token.trim());
        }
        self.send_model(model, payload);
    }

    /// Another pick for this chat still waits for its reply: it is the user's choice now.
    fn newer_model_pick(&self, than: u64) -> bool {
        let view = self.view_id;
        self.pending.iter().any(|(id, p)| {
            *id > than && p.owner == Some(view) && matches!(p.action, Action::Model(..))
        })
    }

    pub(in crate::core) fn model_rejected(
        &mut self,
        rpc: u64,
        binding: u64,
        model: &Model,
        why: &str,
    ) {
        self.record_model_pick_outcome(rpc, binding, model, false);
        self.end_new_chat_pick(rpc);
        self.model_switch.resend.take_if(|id| *id == rpc);
        if self.binding == binding && !self.newer_model_pick(rpc) {
            let why = self.redact(why);
            self.model_failed(why);
        }
    }

    /// The gateway answered a pick with `confirmation_required`.
    pub(in crate::core) fn model_guarded(&mut self, rpc: u64, model: Model, v: &Value) {
        if self.model_switch.resend.take_if(|id| *id == rpc).is_some() {
            // Asked twice for one confirmation: a failure, never a loop.
            return self.model_failed(field(v, "confirm_message").trim().to_owned());
        }
        if self.newer_model_pick(rpc) {
            return;
        }
        match v["confirm"].as_str().filter(|t| !t.trim().is_empty()) {
            Some(token) => {
                self.set_confirmation(model, token.into(), field(v, "confirm_message").into());
            }
            None => self.model_failed(field(v, "confirm_message").trim().to_owned()),
        }
    }

    /// A standalone gateway asked about a typed `/model`. It has no token of its own, so this one
    /// only tells the questions apart.
    pub(in crate::core) fn typed_model_guarded(
        &mut self,
        target: String,
        typed: String,
        confirmed: bool,
        message: String,
    ) {
        if confirmed {
            // Asked twice for one confirmation: a failure, never a loop.
            return self.model_failed(message.trim().to_owned());
        }
        let target = Model {
            model: target,
            ..Default::default()
        };
        self.set_confirmation(target, uuid(), message);
        if let Some(ask) = &mut self.model_switch.ask {
            ask.typed = Some(typed);
        }
    }

    pub(in crate::core) fn model_applied(&mut self, rpc: u64) {
        self.model_switch.resend.take_if(|id| *id == rpc);
        self.clear_confirmation();
    }

    /// A pick made during a turn is resolved when the turn ends. Reads the outcomes that did
    /// not apply it. `prev_seq` is the chat's cursor from before this event.
    pub(in crate::core) fn note_deferred_pick(&mut self, params: &Value, prev_seq: u64) {
        let p = &params["payload"];
        let fresh = params["seq"]
            .as_u64()
            .is_none_or(|seq| seq == 0 || seq > prev_seq);
        let generation = params["execution_generation"]
            .as_u64()
            .or_else(|| p["execution_generation"].as_u64());
        if params["type"] != "session.updated"
            || !fresh
            || generation.is_some_and(|g| g < self.chat.generation)
        {
            return;
        }
        match (field(p, "operation"), field(p, "status")) {
            ("reasoning", "refused") => {
                let why = [field(p, "detail"), field(p, "reason")];
                let why = why.into_iter().find(|s| !s.is_empty()).unwrap_or_default();
                self.model_failed(why.to_owned());
            }
            ("model", "refused") => {
                self.release_queued_pick();
                self.end_deferred_status(field(p, "target_model"));
                // `info` already painted the committed `model` this event carries.
                let reason = field(p, "reason");
                let sign_in =
                    (reason == "provider_reauth_required").then(|| field(p, "field").to_owned());
                let detail = field(p, "detail").trim();
                let text = match reason {
                    "provider_reauth_required" => detail,
                    "model_resolution_failed" if !detail.is_empty() => detail,
                    _ => reason,
                };
                let profile = self.profile().to_owned();
                self.model_switch.notice = Some(ModelNotice {
                    profile,
                    sign_in,
                    text: text.to_owned(),
                });
            }
            ("model", "confirmation_required") => {
                let pick = &p["payload"];
                let Some(token) = p["confirm"].as_str().filter(|t| !t.trim().is_empty()) else {
                    return;
                };
                if !pick.is_object() || field(pick, "model").is_empty() {
                    return;
                }
                let named = |first: &Value, second: &str| match first.as_str() {
                    Some(name) if !name.is_empty() => name.to_owned(),
                    _ => second.to_owned(),
                };
                let target = Model {
                    model: named(&p["target_model"], field(pick, "model")),
                    provider: named(&p["target_provider"], field(pick, "provider")),
                };
                self.model_switch.from_menu = self.release_queued_pick();
                self.end_deferred_status(field(pick, "model"));
                self.end_deferred_status(&target.model);
                let committed = Model {
                    model: field(p, "committed_model").to_owned(),
                    provider: field(p, "committed_provider").to_owned(),
                };
                if !committed.model.is_empty() && !same_model(&committed, &self.chat.model) {
                    self.chat
                        .info(&json!({"model": committed.model, "provider": committed.provider}));
                }
                if !self.newer_model_pick(0) {
                    let message = field(p, "confirm_message").to_owned();
                    self.ask_model(target, token.to_owned(), message, pick.clone());
                }
            }
            _ => {}
        }
    }

    /// The gateway did not apply the queued menu pick, so new chats must not start with it.
    fn release_queued_pick(&mut self) -> bool {
        let Some(model) = self.model_switch.queued.take() else {
            return false;
        };
        self.choose_for_new_chats(ModelChoice::Refused(model));
        true
    }

    fn end_deferred_status(&mut self, model: &str) {
        if self.chat.status == deferred_status(model) {
            self.chat.status.clear();
        }
    }
}

#[cfg(test)]
#[path = "model_switch_tests.rs"]
mod tests;
