//! Canonical Bot Chat start, supersession, in-place placement, and abandoned-attach cleanup.
use super::*;
use async_channel::TrySendError;

impl Client {
    /// Returns the profile of a foreground, non-cancelled pending Bot Chat lookup/attach.
    pub fn bot_pending_foreground(&self) -> Option<&str> {
        self.bot
            .as_ref()
            .filter(|v| !v.background && !v.cancelled)
            .map(|v| v.profile.as_str())
    }

    /// Cancels an active foreground Bot Chat visit (matching `profile` when given).
    ///
    /// If an attach RPC is already in flight, dropping its receiver causes
    /// [`Self::deliver_bot_attach`] to detach the returned subscription once it arrives.
    pub fn cancel_bot(&mut self, profile: Option<&str>) -> bool {
        let matches = self
            .bot
            .as_ref()
            .is_some_and(|v| !v.background && profile.is_none_or(|p| v.profile == p));
        if matches {
            self.bot = None;
        }
        matches
    }

    /// Starts resolving `profile`'s canonical `"Bot Chat"` (`in_place` replaces the source tab
    /// when it has no unsent draft and is not protected; `false` always opens beside it).
    ///
    /// Coalesces repeated foreground requests for the same profile (upgrading `in_place` to `false`
    /// if a later request asks for a tab) and supersedes any earlier visit for a different target.
    pub fn start_bot_mode(&mut self, profile: &str, in_place: bool) -> bool {
        let remote = crate::remote_owner::is_remote(profile);
        if remote {
            if self.remote_slot(profile).is_none()
                && crate::remote_owner::account(profile).is_none()
            {
                return false;
            }
        } else {
            let phase = if self.is_remote_slot() {
                self.home_phase()
            } else {
                self.phase
            };
            if phase != Phase::Online || !self.agent_available(profile) {
                return false;
            }
        }
        let Some(source) = self
            .tabs
            .get(self.routing.unwrap_or(self.selected))
            .map(|t| t.view_id)
        else {
            return false;
        };
        if let Some(visit) = self
            .bot
            .as_mut()
            .filter(|v| v.profile == profile && !v.cancelled && !v.background)
        {
            if !in_place {
                visit.in_place = false;
            }
            return true;
        }
        let slot = if remote {
            self.ensure_remote_slot(profile)
        } else {
            let front = self.focus_home();
            let slot = self.ensure_agent(profile);
            if let Some(s) = slot
                && self.activate(s)
                && self.phase == Phase::Lost
            {
                self.reconnect();
            }
            self.activate(front);
            slot
        };
        let Some(slot) = slot else {
            return false;
        };
        self.bot = Some(Visit {
            slot,
            profile: profile.into(),
            source,
            step: Step::Dial,
            cancelled: false,
            background: false,
            in_place,
        });
        true
    }

    pub(super) fn place_bot_tab(&mut self, source: u64, in_place: bool) {
        if in_place
            && let Some(src) = self.tabs.iter().position(|t| t.view_id == source)
            && !self.tabs[src].has_draft()
            && !self.protected(&self.tabs[src])
            && !self.bot_source_has_unsent_state(&self.tabs[src])
        {
            self.save_tab_transcript_at(src);
            let (src_slot, sid, sub) = {
                let tab = &self.tabs[src];
                (tab.slot, tab.chat.id.clone(), tab.chat.subscription.clone())
            };
            if !sid.is_empty() && !sub.is_empty() {
                let cur_slot = self.slot;
                if src_slot == cur_slot || self.activate(src_slot) {
                    self.rpc(
                        Action::Detach,
                        "session.detach",
                        json!({"session_id": sid, "subscription_id": sub}),
                    );
                    if self.slot != cur_slot {
                        self.activate(cur_slot);
                    }
                }
            }
            self.last_view += 1;
            let mut tab = Tab::new(self.last_view);
            tab.slot = self.slot;
            tab.profile = self.profile().into();
            self.tabs[src] = tab;
            self.selected = src;
            return;
        }
        self.push_draft();
    }

    pub(in crate::core) fn fail_bot_attach(
        &mut self,
        tx: async_channel::Sender<Value>,
        message: &str,
    ) {
        let _ = self.note_omit_refused(message);
        if tx.is_closed() {
            self.flush_bot();
        }
    }

    pub(in crate::core) fn deliver_bot_attach(
        &mut self,
        tx: async_channel::Sender<Value>,
        v: Value,
    ) {
        if !self.in_scope(&v) {
            if tx.is_closed() {
                self.flush_bot();
            }
            return;
        }
        if let Err(TrySendError::Closed(v)) = tx.try_send(v) {
            let id = field(&v, "session_id");
            let sub = field(&v, "subscription_id");
            let owned = !sub.is_empty()
                && self
                    .tabs
                    .iter()
                    .any(|t| t.slot == self.slot && t.chat.subscription == sub);
            if !id.is_empty() && !sub.is_empty() && !owned {
                self.rpc(
                    Action::Detach,
                    "session.detach",
                    json!({"session_id": id, "subscription_id": sub}),
                );
            }
            self.flush_bot();
        }
    }

    fn bot_source_has_unsent_state(&self, t: &Tab) -> bool {
        !t.queue.entries.is_empty()
            || t.queue.active_send.is_some()
            || t.queue.sending_entry.is_some()
            || !t.queue.pending_entries.is_empty()
            || !t.queue.steering_ids.is_empty()
            || !t.queue.kept.items.is_empty()
            || self.tab_recovery_restarting(t)
            || self.opening_tab(t.view_id)
    }

    fn bot_refresh_blocked(&self, t: &Tab) -> bool {
        // Keep user-parked queues (`t.queue.parked`) and reclaimed tabs (`t.retry` without kept
        // unconfirmed sends) eligible for deferred refresh while blocking active drains,
        // Stop/restart-held queues (`t.chat.queue_held`), restarts, and retained unconfirmed
        // submission IDs until settled.
        let blocked_queue = !t.queue.entries.is_empty() && !t.queue.parked;
        self.protected(t)
            || blocked_queue
            || self.tab_recovery_restarting(t)
            || t.queue.active_send.is_some()
            || t.queue.sending_entry.is_some()
            || !t.queue.pending_entries.is_empty()
            || !t.queue.steering_ids.is_empty()
            || !t.queue.kept.items.is_empty()
    }

    /// Refreshes the Bot Chat tab at `index` immediately when idle, or defers the refresh until
    /// the running reply, draining queue, and pending tab RPCs finish (never dropping drafts,
    /// queued messages, or active turns).
    pub fn refresh_bot_when_idle(&mut self, index: usize) {
        self.refresh_or_defer_bot_at(index, None);
    }

    pub(super) fn refresh_or_defer_bot_at(&mut self, index: usize, tip: Option<&str>) {
        let Some((view_id, stored, blocked, quiet_for_resume, online, asleep)) =
            self.tabs.get(index).map(|t| {
                let quiet = !t.chat.busy
                    && !t.chat.compaction.working
                    && t.chat.queued == 0
                    && t.queue.entries.is_empty()
                    && t.queue.active_send.is_none()
                    && t.queue.sending_entry.is_none();
                (
                    t.view_id,
                    t.chat.stored.clone(),
                    self.bot_refresh_blocked(t),
                    quiet,
                    self.phase_for(t) == Phase::Online,
                    t.is_asleep(),
                )
            })
        else {
            return;
        };
        let next_tip = tip.map(str::trim).filter(|s| !s.is_empty());
        if stored.is_empty() && next_tip.is_none() {
            return;
        }
        let opening = self.opening_tab(view_id);
        if !online || blocked || asleep || opening {
            // `Action::Resume` counts as a pending RPC inside `protected`, so coalesce rapid
            // re-clicks while an identical resume is already in flight and no turn is active.
            let already_resuming_same = online
                && !asleep
                && opening
                && quiet_for_resume
                && next_tip.is_none_or(|t| t == stored);
            if !already_resuming_same {
                let entry = &mut self.tabs[index].bot_refresh_deferred;
                if let Some(t) = next_tip {
                    *entry = Some(t.to_owned());
                } else if entry.is_none() {
                    *entry = Some(String::new());
                }
            }
            return;
        }
        if let Some(t) = next_tip {
            self.tabs[index].chat.stored = t.to_owned();
        }
        self.with_tab(index, Self::refresh_chat);
    }

    fn flush_deferred_bot_at(&mut self, index: usize) -> bool {
        let Some((view_id, has_bot, has_stored, ready)) = self.tabs.get(index).map(|t| {
            let pending = t.bot_refresh_deferred.as_ref();
            let has_stored =
                !t.chat.stored.is_empty() || pending.is_some_and(|tip| !tip.is_empty());
            let ready = pending.is_some()
                && !self.bot_refresh_blocked(t)
                && self.phase_for(t) == Phase::Online
                && !t.is_asleep()
                && !self.opening_tab(t.view_id);
            (t.view_id, t.bot_root.is_some(), has_stored, ready)
        }) else {
            return false;
        };
        if !ready {
            return false;
        }
        let Some(tip) = self.tabs[index].bot_refresh_deferred.take() else {
            return false;
        };
        if !has_bot || !has_stored {
            return false;
        }
        if !tip.is_empty() {
            self.tabs[index].chat.stored = tip;
        }
        self.with_tab(index, Self::refresh_chat);
        self.opening_tab(view_id)
    }

    pub(in crate::core) fn flush_deferred_bot_refresh_here(&mut self) {
        let idx = self.selected;
        let _ = self.flush_deferred_bot_at(idx);
    }

    /// Starts any deferred Bot Chat refreshes whose tab is now idle, online, and unblocked.
    pub fn flush_deferred_bot_refreshes(&mut self) -> bool {
        let mut flushed = false;
        for i in 0..self.tabs.len() {
            flushed |= self.flush_deferred_bot_at(i);
        }
        flushed
    }
}
