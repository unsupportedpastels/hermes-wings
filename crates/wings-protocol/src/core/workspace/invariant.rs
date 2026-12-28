//! Invariant helpers keeping `Client` tab cursors and `Deref` total.
use super::*;

impl Client {
    pub fn park_primary(&mut self) -> bool {
        let Some(main) = self.tabs.first() else {
            return false;
        };
        if self.phase != Phase::Online
            || main.slot != self.slot
            || main.chat.stored.is_empty()
            || self.protected(main)
            || !self.sessions.iter().any(|s| main.owns_session(&s.id))
            || self.closed.iter().filter(|entry| entry.parked).count() >= 31
        {
            return false;
        }
        let single = self.tabs.len() == 1;
        let slot = self.slot;
        self.close_or_park(0, true, false);
        if !single {
            // Closing can select the neighboring agent. New stays with its issuer.
            self.activate(slot);
            self.push_draft();
            self.tabs.rotate_right(1);
            self.select(0);
        }
        true
    }

    pub fn opening_tab(&self, view: u64) -> bool {
        let Some(index) = self.index_of(view) else {
            return false;
        };
        self.pending_for(self.tabs[index].slot).values().any(|p| {
            p.owner == Some(view)
                && matches!(
                    p.action,
                    Action::Create | Action::Resume | Action::CompactResume(_) | Action::Replay
                )
        })
    }

    pub fn index_of(&self, view_id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.view_id == view_id)
    }

    /// Returns the routed tab when set and in bounds, otherwise the selected tab.
    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.routing.unwrap_or(self.selected))
    }

    /// Returns a mutable reference to the routed or selected tab when in bounds.
    pub fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.routing.unwrap_or(self.selected))
    }

    pub(in crate::core) fn clamp_tab_cursors(&mut self) {
        self.routing = self.routing.filter(|&i| i < self.tabs.len());
        self.selected = self
            .tabs
            .len()
            .checked_sub(1)
            .map_or(0, |last| self.selected.min(last));
    }

    pub(in crate::core) fn on_tab_removed(&mut self, index: usize) {
        self.routing = match self.routing {
            Some(r) if r == index => None,
            Some(r) if r > index => Some(r - 1),
            other => other,
        };
        self.clamp_tab_cursors();
    }

    pub(in crate::core) fn ensure_non_empty_tab(&mut self) {
        if self.tabs.is_empty() {
            self.routing = None;
            self.push_draft();
        }
        self.clamp_tab_cursors();
    }

    pub(super) fn deref_tab(&self) -> &Tab {
        if self.tabs.is_empty() {
            return self
                .empty_tab_fallback
                .get_or_init(|| Box::new(Tab::new(0)));
        }
        let idx = self
            .routing
            .filter(|&i| i < self.tabs.len())
            .unwrap_or_else(|| self.selected.min(self.tabs.len() - 1));
        &self.tabs[idx]
    }

    pub(super) fn deref_tab_mut(&mut self) -> &mut Tab {
        if let Some(idx) = self.routing.filter(|&i| i < self.tabs.len()) {
            return &mut self.tabs[idx];
        }
        self.ensure_non_empty_tab();
        let idx = self.routing.unwrap_or(self.selected);
        &mut self.tabs[idx]
    }

    pub(in crate::core) fn tab_cursor_ids(&self) -> (Option<u64>, Option<u64>) {
        let active = self.tabs.get(self.selected).map(|t| t.view_id);
        let routed = self
            .routing
            .and_then(|i| self.tabs.get(i))
            .map(|t| t.view_id);
        (active, routed)
    }

    pub(in crate::core) fn restore_tab_cursor_ids(
        &mut self,
        active: Option<u64>,
        routed: Option<u64>,
    ) {
        if let Some(idx) = active.and_then(|id| self.index_of(id)) {
            self.selected = idx;
        }
        self.routing = routed.and_then(|id| self.index_of(id));
        self.clamp_tab_cursors();
    }

    pub(super) fn restore_routing(
        &self,
        previous: Option<usize>,
        previous_len: usize,
    ) -> Option<usize> {
        if previous.is_some_and(|i| i < previous_len) {
            previous.filter(|&i| i < self.tabs.len())
        } else {
            previous
        }
    }
}
