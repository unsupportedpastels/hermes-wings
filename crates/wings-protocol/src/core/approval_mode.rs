//! Changes `approvals.mode` on the agent that owns a chat.

use super::Client;

impl Client {
    /// Asks the agent of chat `view` for `mode`, or the agent in use when no chat is open. The mode
    /// shown changes when the server confirms it, not before.
    pub fn set_approval_mode_for(&mut self, view: Option<u64>, mode: &str) {
        match view.and_then(|view| self.index_of(view)) {
            Some(index) => self.with_tab(index, |agent| agent.approval(Some(mode))),
            None => self.approval(Some(mode)),
        }
    }
}
