//! Saving the goal card's "Edit goal" and "Add criterion" dialogs.
//!
//! Save re-reads the goal first and sends the text only when the gateway still holds the very goal
//! the dialog was opened on (`status-stack/goal-dialogs.tsx`, `commitGoalDialog`). The write carries
//! the same guards, so a goal replaced in between is refused by the gateway too.

use serde_json::{Value, json};

use super::{SessionControlGoal, SessionControlSnapshot, Stamp};
use crate::core::Client;

/// The goal a dialog was opened on: the same text created at the same time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalRound {
    pub title: String,
    pub created_at: Option<Stamp>,
}

impl GoalRound {
    /// The round `goal` is in.
    pub fn of(goal: &SessionControlGoal) -> Self {
        Self {
            title: goal.title.clone(),
            created_at: goal.created_at,
        }
    }

    /// `true` while `goal` is still this round. A missing creation time falls back to the text.
    pub fn matches(&self, goal: &SessionControlGoal) -> bool {
        goal.status != "done"
            && goal.title == self.title
            && (self.created_at.is_none()
                || goal.created_at.is_none()
                || goal.created_at == self.created_at)
    }
}

/// Which dialog is being saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalSaveKind {
    EditGoal,
    AddCriterion,
}

impl GoalSaveKind {
    fn action(self) -> &'static str {
        match self {
            Self::EditGoal => "goal.edit",
            Self::AddCriterion => "subgoal.add",
        }
    }
}

/// Why a dialog could not be saved; its text stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalSaveError {
    /// The gateway now holds another goal.
    Changed,
    /// The connection was lost or the reply was unusable, so the outcome is not known.
    Interrupted,
    /// The gateway refused; already redacted.
    Refused(String),
}

/// One dialog save between its first read and the last reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::core) struct GoalSave {
    pub(super) draft: u64,
    kind: GoalSaveKind,
    round: GoalRound,
    text: String,
    /// Guards an older gateway refused by name: 1 drops the creation time, 2 the title too.
    weaker: u8,
}

impl GoalSave {
    fn sends_created_at(&self) -> bool {
        self.weaker == 0 && self.round.created_at.is_some()
    }

    fn args(&self) -> Value {
        let mut args = json!({ "text": self.text });
        if self.weaker < 2 {
            args["expected_title"] = json!(self.round.title);
        }
        if let Some(at) = self.round.created_at.filter(|_| self.sends_created_at()) {
            args["expected_created_at"] = json!(at.secs());
        }
        args
    }

    /// The next weaker guard level, when `message` refuses exactly the guard it drops.
    fn weaker_after(&self, message: &str) -> Option<u8> {
        let refuses = |field: &str| {
            message.contains(&format!(
                "invalid params for session.control: args.{field}:"
            )) || message.trim() == "invalid_params"
        };
        if self.sends_created_at() {
            refuses("expected_created_at").then_some(1)
        } else {
            (self.weaker < 2
                && self.kind == GoalSaveKind::AddCriterion
                && refuses("expected_title"))
            .then_some(2)
        }
    }
}

impl Client {
    /// Saves a goal dialog identified by `draft`. Returns `false` when nothing was sent, which
    /// includes any other unanswered action on the chat.
    pub fn save_goal_dialog(
        &mut self,
        view_id: u64,
        draft: u64,
        kind: GoalSaveKind,
        round: GoalRound,
        text: &str,
    ) -> bool {
        let (Some(tab_ix), text) = (self.index_of(view_id), text.trim()) else {
            return false;
        };
        let mut sent = false;
        self.with_tab(tab_ix, |c| {
            let control = &c.chat.status_stack.control;
            if text.is_empty() || control.pending_action.is_some() || control.save.is_some() {
                return;
            }
            sent = c.send_control_read();
            if sent {
                let control = &mut c.chat.status_stack.control;
                control.saved = None;
                control.pending_action = Some(kind.action().to_owned());
                control.save = Some(GoalSave {
                    draft,
                    kind,
                    round,
                    text: text.to_owned(),
                    weaker: 0,
                });
            }
        });
        sent
    }

    /// Takes the outcome of the last finished dialog save on `view_id`'s chat.
    pub fn take_goal_save_result(
        &mut self,
        view_id: u64,
    ) -> Option<(u64, Result<(), GoalSaveError>)> {
        let ix = self.index_of(view_id)?;
        self.tabs[ix].chat.status_stack.control.saved.take()
    }

    /// Continues a waiting save with the read it asked for.
    pub(super) fn continue_goal_save(&mut self, read: Result<SessionControlSnapshot, String>) {
        let Some(save) = self.chat.status_stack.control.save.clone() else {
            return;
        };
        let same = match read {
            Ok(snapshot) => snapshot.goal.is_some_and(|goal| save.round.matches(&goal)),
            Err(message) => {
                let error = if message.is_empty() {
                    GoalSaveError::Interrupted
                } else {
                    GoalSaveError::Refused(message)
                };
                return self.finish_goal_save(Err(error));
            }
        };
        if !same {
            self.finish_goal_save(Err(GoalSaveError::Changed));
        } else if !self.send_control_action(save.kind.action(), save.args()) {
            self.finish_goal_save(Err(GoalSaveError::Interrupted));
        }
    }

    /// Resends the save without a guard an older gateway does not know. Nothing was applied.
    pub(super) fn retry_goal_save_without(&mut self, message: &str) -> bool {
        let Some(save) = self.chat.status_stack.control.save.as_mut() else {
            return false;
        };
        let Some(weaker) = save.weaker_after(message) else {
            return false;
        };
        save.weaker = weaker;
        // The goal is checked again before the weaker form goes out.
        self.chat.status_stack.control.pending_action = Some(save_action(self));
        self.send_control_read()
    }

    pub(super) fn finish_goal_save(&mut self, result: Result<(), GoalSaveError>) {
        let control = &mut self.chat.status_stack.control;
        if let Some(save) = control.save.take() {
            control.saved = Some((save.draft, result));
            if control.action_rpc.is_none() {
                control.pending_action = None;
            }
        }
    }
}

fn save_action(client: &Client) -> String {
    let save = client.chat.status_stack.control.save.as_ref();
    save.map_or("", |s| s.kind.action()).to_owned()
}
