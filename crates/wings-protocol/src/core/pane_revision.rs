//! Changes visible to a mounted chat. Never retain a second copy of a draft,
//! queue, transcript, attachment or prompt just to decide whether to redraw it.
use super::{Action, Client, Pending, Phase, Tab};

/// A view can see both chat-local changes and settings of its owning socket.
/// Do not use the foreground socket's epoch for a parked or remote view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneRevision {
    view: u64,
    binding: u64,
    local: u64,
    timeline: u64,
    revision: u64,
    generation: u64,
    busy: bool,
    subagents: u64,
    history: (bool, bool, bool, bool),
    /// The chat is being attached: its box queues, and says so when it takes long.
    opening: bool,
    phase: Phase,
    connection: u128,
    approval: Option<u64>,
    roster: u64,
}

impl Tab {
    /// Mark a local edit not accompanied by a transcript change. Consumers
    /// compare their own last revision, so reading one window never clears it
    /// for another. The counter belongs to the tab even when the strip moves.
    pub fn invalidate_pane(&mut self) {
        self.pane_revision = self.pane_revision.wrapping_add(1);
    }

    pub fn set_pane_draft(&mut self, value: &str) {
        self.draft.clear();
        self.draft.push_str(value);
        self.invalidate_pane();
    }
}

impl Client {
    /// Identifies this chat's socket incarnation even if a fresh replay
    /// retained its view, agent and binding.
    pub fn pane_connection_epoch(&self, tab: &Tab) -> u128 {
        self.parked
            .get(&tab.slot)
            .map_or(self.sidebar_epoch, |s| s.sidebar_epoch)
            .as_u128()
    }

    pub fn pane_revision(&self, tab: &Tab) -> PaneRevision {
        PaneRevision {
            view: tab.view_id,
            binding: tab.binding,
            local: tab.pane_revision,
            timeline: tab.chat.timeline_revision,
            revision: tab.chat.revision,
            generation: tab.chat.generation,
            busy: tab.chat.busy,
            subagents: tab.chat.subagent_rev,
            history: (
                tab.history.is_loading(),
                tab.history.has_older(),
                tab.history.is_unconfirmed(),
                tab.history.loading_older(),
            ),
            opening: self.opening_tab(tab.view_id),
            phase: self.phase_for(tab),
            connection: self.pane_connection_epoch(tab),
            approval: self.approval_revision_for(tab),
            roster: self.roster_revision_for_tab(tab),
        }
    }

    /// Invalidate *before* consuming the pending action. Errors and replies
    /// that replace a row with another of identical size are visible too.
    pub(super) fn note_pane_receipt(&mut self, pending: &Pending) {
        match &pending.action {
            Action::Models
            | Action::DefaultEffort
            | Action::List { .. }
            | Action::SlashCatalog(..) => {
                for t in self.tabs.iter_mut().filter(|t| t.slot == self.slot) {
                    t.invalidate_pane();
                }
            }
            Action::DisplayPrefs | Action::PickerUsage(_) => {
                for t in &mut self.tabs {
                    t.invalidate_pane();
                }
            }
            _ => {
                if let Some(index) = pending.owner.and_then(|view| self.index_of(view)) {
                    self.tabs[index].invalidate_pane();
                }
            }
        }
    }
}
