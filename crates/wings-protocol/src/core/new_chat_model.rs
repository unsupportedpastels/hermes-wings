//! The model picked for new chats (Desktop's composer selection in `store/session.ts`).
//!
//! A pick in the model menu also becomes the model of the agent's next new chats once the gateway
//! accepts it. The app saves the choice and hands it back per agent; a chat that already exists
//! keeps its own model. `/model` and the Settings default never change the choice.
use super::effort::ModelWriteOutcome;
use super::{Client, Model, Tab, model_label};

/// A change to save, for the agent `profile` at `url`.
#[derive(Clone, Debug)]
pub struct NewChatModelChange {
    pub url: String,
    pub profile: String,
    pub change: ModelChoice,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModelChoice {
    /// New chats start with this model.
    Picked(Model),
    /// This pick did not apply after all. It is dropped if it is still the choice.
    Refused(Model),
    /// New chats follow the default again.
    Default,
}

fn is_new_chat(tab: &Tab) -> bool {
    tab.chat.id.is_empty() && tab.chat.stored.is_empty() && tab.bot_root.is_none()
}

impl Client {
    /// Sets the choice for the active agent. The app only passes a model that can be used.
    pub fn set_new_chat_model(&mut self, model: Option<Model>) {
        let models = &mut self.picker_usage.new_chat_models;
        match model.filter(|m| !m.model.trim().is_empty()) {
            Some(model) => models.insert(self.slot, model),
            None => models.remove(&self.slot),
        };
    }

    /// Switches the model of `view_id`'s chat and leaves the choice for new chats alone.
    pub fn switch_only_this_chat(&mut self, view_id: u64, model: Model) -> ModelWriteOutcome {
        let outcome = self.select_model_for_view(view_id, model, None);
        if let ModelWriteOutcome::PendingRpc { rpc_id, .. } = outcome
            && let Some(index) = self.index_of(view_id)
        {
            self.with_tab(index, |c| {
                c.end_new_chat_pick(rpc_id);
            });
        }
        outcome
    }

    /// The choice that `tab` would start with, if `tab` is a new chat.
    pub fn new_chat_model(&self, tab: &Tab) -> Option<&Model> {
        self.picker_usage
            .new_chat_models
            .get(&tab.slot)
            .filter(|_| is_new_chat(tab))
    }

    /// Whether `tab` is a new chat that does not start with the default model.
    pub fn has_picked_model(&self, tab: &Tab) -> bool {
        tab.chat.id.is_empty()
            && (!tab.chat.model.model.trim().is_empty() || self.new_chat_model(tab).is_some())
    }

    /// The model `session.create` names, or `None` to let the gateway use its default.
    pub(super) fn model_for_create(&self) -> Option<&Model> {
        let own = &self.chat.model;
        if own.model.trim().is_empty() {
            self.new_chat_model(self)
        } else {
            Some(own)
        }
    }

    /// Whether the active agent's list offers `model`. A list that is not loaded says nothing.
    pub fn offers_model(&self, model: &Model) -> bool {
        let id = model.model.trim();
        let plain = id.strip_suffix("-fast").unwrap_or(id);
        let base = model_label::context_pick_base(plain).unwrap_or(plain);
        self.model_catalog.is_empty()
            || self
                .model_catalog
                .iter()
                .filter(|p| {
                    model.provider.is_empty() || p.slug.eq_ignore_ascii_case(&model.provider)
                })
                .any(|p| p.models.iter().any(|m| m == id || m == plain || m == base))
    }

    /// The choice set for the active agent.
    pub fn active_new_chat_model(&self) -> Option<&Model> {
        self.picker_usage.new_chat_models.get(&self.slot)
    }

    pub fn has_new_chat_model_changes(&self) -> bool {
        !self.picker_usage.new_chat_changes.is_empty()
    }

    /// Takes the changes to save, oldest first.
    pub fn take_new_chat_model_changes(&mut self) -> Vec<NewChatModelChange> {
        std::mem::take(&mut self.picker_usage.new_chat_changes)
    }

    pub(super) fn choose_for_new_chats(&mut self, change: ModelChoice) {
        if self.bot_root.is_some() {
            return;
        }
        if let Some(conn) = self.connection.as_ref() {
            self.picker_usage.new_chat_changes.push(NewChatModelChange {
                url: conn.url.clone(),
                profile: conn.profile.clone(),
                change,
            });
        }
    }

    /// The menu sent a pick for an existing chat. It counts when `rpc` is accepted.
    pub(super) fn expect_new_chat_pick(&mut self, rpc: u64) {
        self.picker_usage.new_chat_picks.insert((self.slot, rpc));
    }

    /// Ends the wait for `rpc`, returning whether it came from the menu.
    pub(super) fn end_new_chat_pick(&mut self, rpc: u64) -> bool {
        self.picker_usage.new_chat_picks.remove(&(self.slot, rpc))
    }
}

#[cfg(test)]
#[path = "new_chat_model_tests.rs"]
mod tests;
