//! Tab idle and protection guards.

use super::{Action, Client, ClosedTab, Phase, Tab, WorkspaceMode};

impl Tab {
    /// Restores a closed tab's draft, staged attachments, and any held failed submissions,
    /// promoting the oldest held submission when the restored composer is clear.
    pub(in crate::core) fn restore_closed_draft(
        &mut self,
        draft: String,
        files: super::attachments::Files,
        unsent: super::queue::Unsent,
    ) {
        self.draft = draft;
        self.files = files;
        self.put_unsent(unsent);
    }
}

impl ClosedTab {
    pub(in crate::core) fn from_tab(mut tab: Tab, parked: bool) -> Self {
        let unsent = tab.take_unsent();
        let bot_root = match tab.workspace_mode {
            WorkspaceMode::Bots => tab.bot_root,
            WorkspaceMode::Sessions => None,
        };
        Self {
            view: tab.view_id,
            before: None,
            slot: tab.slot,
            parked,
            by_user: true,
            workspace_mode: tab.workspace_mode,
            bot_root,
            stored: tab.chat.stored,
            lookup: tab.lookup,
            draft: tab.draft,
            draft_key: tab.draft_key,
            profile: tab.profile,
            draft_directory: tab.draft_directory,
            files: tab.files,
            unsent,
            model: tab.chat.model,
            effort: tab.chat.effort,
        }
    }

    /// `agent`'s chat `stored`, or its new chat `draft_key`, with `text` in the box.
    pub(in crate::core) fn for_draft(
        agent: &str,
        stored: &str,
        draft_key: &str,
        text: String,
    ) -> Self {
        let mut tab = Tab::new(0);
        tab.profile = agent.to_owned();
        (tab.lookup, tab.chat.stored) = (stored.to_owned(), stored.to_owned());
        (tab.draft_key, tab.draft) = (draft_key.to_owned(), text);
        let mut work = Self::from_tab(tab, false);
        work.by_user = false;
        work
    }

    pub(in crate::core) fn holds_work(&self) -> bool {
        let text = !self.draft.trim().is_empty() || self.files.any() || !self.unsent.is_empty();
        text && !(self.stored.is_empty() && self.draft_key.is_empty())
    }
}

impl Client {
    pub fn protected(&self, t: &Tab) -> bool {
        // An unanswered model switch keeps its chat open. It does not hold a send: the
        // gateway changed nothing, so the current model runs it.
        t.has_pending_confirmation() || self.protected_if(t, true)
    }

    pub(in crate::core) fn protected_if(&self, t: &Tab, include_approvals: bool) -> bool {
        t.chat.queued > 0 || self.protected_except_queue(t, include_approvals)
    }

    fn protected_except_queue(&self, t: &Tab, include_approvals: bool) -> bool {
        t.chat.busy
            || t.chat.compaction.working
            || t.chat
                .questions
                .iter()
                .any(|q| include_approvals || !q.approval)
            || t.creating.is_some()
            || t.creating_slash.is_some()
            || self.pending_for(t.slot).values().any(|p| {
                p.owner == Some(t.view_id)
                    && !matches!(
                        p.action,
                        Action::Slash
                            | Action::SlashExec(_)
                            | Action::PathComplete
                            | Action::PreAttach { .. }
                            | Action::Capabilities(..)
                            | Action::Breakdown(_)
                            | Action::ProcessList(_)
                            | Action::SessionWorktrees(_)
                            | Action::SubagentList(..)
                            | Action::SubagentRoster(_)
                            | Action::SessionControlRead(_)
                            | Action::ApprovalPending(_)
                            | Action::BusyInputMode(..)
                            | Action::Model(..)
                            | Action::Effort(_)
                    )
                    && !matches!(&p.action, Action::SubagentControl(rpc) if rpc.is_read())
            })
    }

    pub(in crate::core) fn ready_for_slash(&self) -> bool {
        self.phase == Phase::Online
            && (self.roster_revision == 0 || self.agent_available(self.profile()))
            && !self.retry
            && !self.history.loading_tail()
            && !self.mail.read_only(self)
            && if self.chat.queued == 0 {
                !self.protected_if(self, false)
            } else {
                // Between completion and the next start, /steer appends to the existing
                // FIFO. Never release a hold or skip any other reason to wait.
                self.server_owns_queue()
                    && !self.chat.queue_held
                    && !self.queue.canonical.owner_held
                    && !self.queue.parked
                    && !self.queue.has_unknown_admission()
                    && !self.protected_except_queue(self, true)
                    && crate::core::slash_exec::parse_slash(&self.draft)
                        .is_some_and(|(cmd, _)| matches!(cmd.as_str(), "steer" | "s"))
            }
    }

    /// Declines the open chat's model switch: the current model stays.
    pub fn cancel_pending_confirmation(&mut self) -> bool {
        self.clear_confirmation()
    }
}
