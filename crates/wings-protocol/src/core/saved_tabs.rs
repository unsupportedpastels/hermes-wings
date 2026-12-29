//! Tabs brought back after a restart. They stay asleep: the gateway hears about a chat only
//! when its tab is shown.

use super::*;

/// The slot of a sleeping tab whose agent has no connection yet.
pub(in crate::core) const NO_SLOT: u64 = u64::MAX;

/// What is kept of an open tab. `chat` is empty for a chat that was never sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedTab {
    pub agent: String,
    pub chat: String,
    pub title: String,
    /// The draft key of an unsent chat.
    pub draft: String,
}

impl Tab {
    /// Restored and not shown yet, so nothing was read for it.
    pub fn is_asleep(&self) -> bool {
        self.asleep
    }

    fn lacks_draft_key(&self) -> bool {
        self.chat.stored.is_empty() && self.draft_key.is_empty() && self.has_draft()
    }

    /// What to save of this tab. `None` for an empty new chat.
    pub fn to_saved(&self) -> Option<SavedTab> {
        self.to_saved_for_layout(false)
    }

    /// A split may have woken this tab before its draft journal is available.
    /// Retain the named slot, even while it has no text. A flat window keeps
    /// the ordinary policy for empty new chats.
    pub fn to_saved_for_layout(&self, split: bool) -> Option<SavedTab> {
        let unsent = self.chat.stored.is_empty();
        let empty = self.draft_key.is_empty() || !(split || self.asleep || self.has_draft());
        // Another machine's chat needs its connection, which is not known this early.
        let far = crate::remote_owner::is_remote(&self.profile);
        if far || self.retired_replay || (unsent && empty) {
            return None;
        }
        Some(SavedTab {
            agent: self.profile.clone(),
            chat: self.chat.stored.clone(),
            title: self.chat.title.clone(),
            draft: if unsent {
                self.draft_key.clone()
            } else {
                String::new()
            },
        })
    }
}

impl Client {
    /// Gives every new chat that holds unsent text its draft key. The key is
    /// `<agent>:__new__:<uuid>` and stays the same until the chat is sent.
    pub fn name_unsent_drafts(&mut self) {
        for tab in &mut self.tabs {
            if tab.lacks_draft_key() {
                tab.own_draft_key();
            }
        }
    }

    /// Whether [`Self::name_unsent_drafts`] has something to do.
    pub fn has_unnamed_drafts(&self) -> bool {
        self.tabs.iter().any(Tab::lacks_draft_key)
    }

    /// Adds saved tabs behind the open ones without asking the gateway anything, and returns
    /// their views in order; `None` for a chat that is already open or an agent that is gone.
    pub fn restore_tabs(&mut self, saved: &[SavedTab]) -> Vec<Option<u64>> {
        saved
            .iter()
            .map(|save| {
                let gone = !self.agents.is_empty() && !self.agent_available(&save.agent);
                let blank = save.chat.is_empty() && save.draft.is_empty();
                let open = self.tabs.iter().any(|t| {
                    t.profile == save.agent
                        && (t.owns_session(&save.chat)
                            || !save.draft.is_empty() && t.draft_key == save.draft)
                });
                if gone || blank || open {
                    return None;
                }
                self.last_view += 1;
                let mut tab = Tab::new(self.last_view);
                tab.slot = self.slot_of(&save.agent).unwrap_or(NO_SLOT);
                tab.profile.clone_from(&save.agent);
                tab.lookup.clone_from(&save.chat);
                tab.chat.stored.clone_from(&save.chat);
                tab.chat.title.clone_from(&save.title);
                tab.draft_key.clone_from(&save.draft);
                (tab.asleep, tab.restored) = (true, !save.chat.is_empty());
                self.tabs.push(tab);
                Some(self.last_view)
            })
            .collect()
    }

    /// Makes `id`, opened alone before the gateway could be asked, one of the tabs that come back.
    /// It goes again when it was not to be opened, or is gone.
    pub fn settle_early_chat(&mut self, id: &str) {
        if self.tabs.len() != 1 || self.chat.stored != id || self.has_draft() {
            return;
        }
        let failed = self.retry && !self.opening();
        if failed || self.resume_last_session != Some(true) {
            self.drop_early_chat();
        } else if self.retry || self.opening() {
            self.restored = true;
        }
    }

    fn slot_of(&self, agent: &str) -> Option<u64> {
        if self.profile() == agent {
            return Some(self.slot);
        }
        let mut parked = self.parked.iter();
        let found = parked.find(|(_, a)| a.connection.as_ref().is_some_and(|c| c.profile == agent));
        found.map(|(slot, _)| *slot)
    }

    /// Gives sleeping tabs of `agent` the connection that just opened for it.
    pub(in crate::core) fn adopt_sleepers(&mut self, agent: &str, slot: u64) {
        for tab in &mut self.tabs {
            if tab.slot == NO_SLOT && tab.profile == agent {
                tab.slot = slot;
            }
        }
    }

    /// Connects the agent of a sleeping tab. `false` when that agent is gone.
    pub(in crate::core) fn rouse(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get(index).filter(|t| t.asleep) else {
            return true;
        };
        let (slot, agent) = (tab.slot, tab.profile.clone());
        if slot == NO_SLOT && self.ensure_agent(&agent).is_none() {
            return false;
        }
        self.tabs[index].asleep = false;
        self.unstow_at(index);
        true
    }

    /// Removes a sleeping tab whose agent is gone; one that only cannot connect now stays.
    pub(in crate::core) fn drop_agentless(&mut self, index: usize) {
        if !self.agents.is_empty() && !self.agent_available(&self.tabs[index].profile) {
            self.missing_restored.push(self.tabs[index].view_id);
            self.sweep_missing_restored();
        }
    }

    /// Whether the tab of `view` can close now: its agent is online, it was never shown, or its
    /// chat is on another machine, which may never answer again.
    pub fn can_close(&self, view: u64) -> bool {
        let tab = self.tabs.iter().find(|t| t.view_id == view);
        tab.is_some_and(|t| {
            let far = crate::remote_owner::is_remote(&t.profile);
            far || t.asleep || self.agent_rests(t.slot) || self.phase_for(t) == Phase::Online
        })
    }

    /// Whether closing the tab of `view` asks first: its chat works, or waits for an answer. A
    /// chat that is only loading does not.
    pub fn asks_to_close(&self, view: u64) -> bool {
        let tab = self.tabs.iter().find(|t| t.view_id == view);
        tab.is_some_and(|t| {
            let chat = &t.chat;
            chat.busy
                || chat.compaction.working
                || chat.queued > 0
                || !chat.questions.is_empty()
                || t.creating.is_some()
                || t.creating_slash.is_some()
                || t.has_pending_confirmation()
        })
    }

    /// Opens the chat of the tab that [`Self::rouse`] woke. An agent that is still connecting
    /// opens it itself once it is online.
    pub(in crate::core) fn load_roused(&mut self) {
        let id = self.chat.stored.clone();
        if self.phase == Phase::Lost {
            self.reconnect();
        } else if self.phase == Phase::Online && !id.is_empty() {
            self.refresh_opened_session(&id);
        }
    }

    /// Removes the tab of a restored chat that no longer exists, without an error and without
    /// offering it for reopening. Unsent text stays, as a new chat.
    pub(in crate::core) fn drop_missing_restored(&mut self, message: &str) -> bool {
        let at = self.routing.unwrap_or(self.selected);
        let lower = message.to_lowercase();
        let missing = lower.contains("session not found") || lower.contains("session_not_found");
        // A message queued before attachment belongs to this chat. Keep
        // the normal retry path instead of rebinding it to a blank tab.
        if !missing
            || !self
                .tabs
                .get(at)
                .is_some_and(|t| t.restored && t.queue.attaching.is_none())
        {
            return false;
        }
        self.tabs[at].restored = false;
        self.missing_restored.push(self.tabs[at].view_id);
        true
    }

    /// Removes the tabs [`Self::drop_missing_restored`] marked, once no reply is being applied.
    pub(in crate::core) fn sweep_missing_restored(&mut self) -> bool {
        let views = std::mem::take(&mut self.missing_restored);
        let mut changed = false;
        for view in views {
            let Some(at) = self.index_of(view) else {
                continue;
            };
            changed = true;
            let tab = &mut self.tabs[at];
            if tab.has_draft() || !tab.queue.entries.is_empty() {
                tab.chat.stored.clear();
                tab.chat.title.clear();
                tab.lookup.clear();
                tab.own_draft_key();
                continue;
            }
            tab.retired_replay = true;
            let before = self.closed.len();
            self.close_or_park(at, false, true);
            self.closed.truncate(before);
        }
        changed
    }

    /// Drops sleeping tabs whose agent was removed. Runs when the agent list arrives.
    pub(in crate::core) fn drop_sleepers_without_agent(&mut self) {
        if self.agents.is_empty() {
            return;
        }
        let (active, routing) = self.tab_cursor_ids();
        let agents = std::mem::take(&mut self.agents);
        self.tabs
            .retain(|t| !t.asleep || Some(t.view_id) == active || agents.contains(&t.profile));
        self.agents = agents;
        self.restore_tab_cursor_ids(active, routing);
    }

    /// Reopens the closed chat `id` of `agent` where it was, with its draft. Closed tabs that
    /// belong to another window stay closed.
    pub fn reopen_chat(&mut self, agent: Option<&str>, id: &str) -> bool {
        let found = self.closed.iter().rposition(|c| {
            agent.is_none_or(|a| a == c.profile)
                && !id.is_empty()
                && (c.stored == id || c.lookup == id || format!("view-{}", c.view) == id)
        });
        let Some(at) = found else {
            return false;
        };
        let entry = self.closed.remove(at);
        let before = entry.before;
        let open: Vec<u64> = self.tabs.iter().map(|t| t.view_id).collect();
        if entry.slot == NO_SLOT {
            // It closed asleep, and its agent has no connection yet.
            let saved = SavedTab {
                agent: entry.profile,
                chat: entry.stored,
                ..SavedTab::default()
            };
            let view = self.restore_tabs(&[saved])[0];
            if let Some(at) = view.and_then(|v| self.index_of(v)) {
                self.select(at);
            }
        } else {
            self.closed.push(entry);
            self.reopen();
        }
        let view = self.view_id;
        if !open.contains(&view)
            && let Some(before) = before.filter(|v| self.index_of(*v).is_some())
        {
            self.reorder_tabs(&[view], Some(before));
        }
        !open.contains(&view)
    }
}

#[cfg(test)]
#[path = "saved_tabs_tests.rs"]
mod tests;
