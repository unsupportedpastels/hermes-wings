//! What the reader opened or closed in the transcript, carried across re-projections.

use std::collections::HashSet;

use crate::model::{TranscriptAction, TranscriptMessage};

/// Open and closed rows of one transcript, by stable row id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowUiState {
    reasoning: HashSet<String>,
    work: HashSet<String>,
    tools: HashSet<String>,
    dismissed: HashSet<String>,
    /// Rows that start open and were closed (file edits showing their diff).
    closed: HashSet<String>,
    tasks: HashSet<(String, String)>,
}

impl RowUiState {
    /// Records which rows of `messages` are open, folded open or dismissed.
    pub fn capture(messages: &[TranscriptMessage]) -> Self {
        let mut out = Self::default();
        for msg in messages {
            if msg.reasoning_expanded {
                out.reasoning.insert(msg.id.clone());
            }
            if msg.work_open {
                out.work.insert(msg.id.clone());
            }
            for tool in &msg.tool_calls {
                if tool.expanded {
                    out.tools.insert(tool.id.clone());
                } else if tool.inline_diff.is_some() {
                    out.closed.insert(tool.id.clone());
                }
                let tasks = tool.open_tasks.iter();
                out.tasks
                    .extend(tasks.map(|t| (tool.id.clone(), t.clone())));
                if tool.work_open {
                    out.work.insert(tool.id.clone());
                }
                if tool.dismissed {
                    out.dismissed.insert(tool.id.clone());
                }
            }
        }
        out
    }

    /// Applies the recorded rows to freshly projected `messages`.
    pub fn restore(&self, messages: &mut [TranscriptMessage]) {
        if *self == Self::default() {
            return;
        }
        for msg in messages {
            msg.reasoning_expanded |= self.reasoning.contains(&msg.id);
            msg.work_open |= self.work.contains(&msg.id);
            for tool in &mut msg.tool_calls {
                tool.expanded |= self.tools.contains(&tool.id);
                tool.expanded &= !self.closed.contains(&tool.id);
                let tasks = self.tasks.iter().filter(|(id, _)| *id == tool.id);
                tool.open_tasks = tasks.map(|(_, task)| task.clone()).collect();
                tool.work_open |= self.work.contains(&tool.id);
                tool.dismissed |= self.dismissed.contains(&tool.id);
            }
        }
    }
}

/// Applies a fold or dismiss action; returns `true` when a row changed.
pub(crate) fn apply(messages: &mut [TranscriptMessage], action: &TranscriptAction) -> bool {
    match action {
        TranscriptAction::ToggleWork(id) => {
            let open = match messages.iter().position(|m| m.id == *id) {
                Some(row) => Some(&mut messages[row].work_open),
                None => messages
                    .iter_mut()
                    .flat_map(|m| m.tool_calls.iter_mut())
                    .find(|t| t.id == *id)
                    .map(|t| &mut t.work_open),
            };
            open.map(|open| *open = !*open).is_some()
        }
        TranscriptAction::ToggleTask(tool_id, task) => messages
            .iter_mut()
            .flat_map(|m| m.tool_calls.iter_mut())
            .find(|t| t.id == *tool_id)
            .map(|t| match t.open_tasks.iter().position(|o| o == task) {
                Some(at) => drop(t.open_tasks.remove(at)),
                None => t.open_tasks.push(task.clone()),
            })
            .is_some(),
        TranscriptAction::DismissTool(id) => messages
            .iter_mut()
            .flat_map(|m| m.tool_calls.iter_mut())
            .find(|t| t.id == *id)
            .map(|t| t.dismissed = true)
            .is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ToolCallItem;

    #[test]
    fn open_and_dismissed_rows_survive_a_reprojection() {
        let fresh = || {
            vec![TranscriptMessage {
                id: "a".into(),
                tool_calls: vec![ToolCallItem {
                    id: "t".into(),
                    ..ToolCallItem::default()
                }],
                ..TranscriptMessage::default()
            }]
        };
        let mut msgs = fresh();
        assert!(apply(&mut msgs, &TranscriptAction::ToggleWork("a".into())));
        assert!(apply(&mut msgs, &TranscriptAction::DismissTool("t".into())));
        assert!(!apply(
            &mut msgs,
            &TranscriptAction::ToggleWork("zz".into())
        ));
        let mut next = fresh();
        RowUiState::capture(&msgs).restore(&mut next);
        assert!(next[0].work_open && next[0].tool_calls[0].dismissed);
        assert!(!next[0].tool_calls[0].expanded);
    }
}
