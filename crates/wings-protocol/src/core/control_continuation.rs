//! Starts the turn a `session.control` action asks for, such as the kickoff of a resumed goal.
use super::{Client, Value, field};

/// Shown when the goal resumed but its continuation could not be submitted.
pub const CONTINUATION_FAILED: &str = "Failed to submit goal continuation";
/// Shown when the goal resumed but a running reply blocks its continuation.
pub const CONTINUATION_BUSY: &str =
    "Goal resumed — chat busy, stop the current reply first (Stop button or Esc) to continue";

impl Client {
    /// The gateway changes the goal itself but leaves the next prompt to the client. Without it
    /// the goal reads as active while nothing runs.
    pub(super) fn start_control_continuation(&mut self, reply: &Value) {
        let dispatch = &reply["dispatch"];
        if dispatch["type"] != "send" {
            return;
        }
        let message = field(dispatch, "message").to_owned();
        let token = reply["goal_resume"].as_str().map(str::to_owned);
        let busy = self.chat.busy;
        if self.submit_hidden_resuming(message, token) {
            return;
        }
        let why = if busy {
            CONTINUATION_BUSY
        } else {
            CONTINUATION_FAILED
        };
        self.chat.status_stack.control.error = Some(why.to_owned());
    }
}

#[cfg(test)]
#[path = "control_continuation_tests.rs"]
mod tests;
