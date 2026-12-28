//! In-flight profile switch state for the chat-switch indicator, as Desktop derives it in
//! store/profile-switch-state.ts:16-70 (`$profileSwitchPending` / `$profileSwitchFailure`, set by
//! `trackProfileSwitch` around the rail activation in store/profile.ts:1214-1239). Wings's
//! activation is the agent connection a rail pick opens (core/agents.rs `ensure_agent` +
//! `activate`): it completes when that slot comes Online and fails when it is Lost (the
//! transport's connect timeout lands there too).
use super::*;
use std::time::{Duration, Instant};

/// app/chat/chat-switch-indicator.tsx:19-20.
pub const SWITCH_SLOW: Duration = Duration::from_millis(2_000);
pub const SWITCH_STALLED: Duration = Duration::from_millis(10_000);
/// sdk/index.ts:206 (`HYDRATION_SYNC_BADGE_TIMEOUT_MS`).
pub const HYDRATION_SYNC_TIMEOUT: Duration = Duration::from_millis(30_000);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSwitch {
    pub profile: String,
    pub slot: u64,
    pub started: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncingSwitch {
    pub profile: String,
    pub generation: u64,
    pub started: Instant,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileSwitch {
    pub pending: Option<PendingSwitch>,
    /// `(profile, slot)` of a switch that failed; terminal until retried or dismissed.
    pub failure: Option<(String, u64)>,
    /// Paint-first wake (`$hydrationSyncProfile`, store/profile.ts:606, sdk/index.ts:277-304).
    pub syncing: Option<SyncingSwitch>,
    /// Queued by `retain_history` on a paint-first wake (`sdk/index.ts:415-418`) and drained by
    /// `Workspace::sync_hydration_wake` so the 30 s cap timer runs on the UI executor.
    pub pending_sync: Option<String>,
    next_sync_gen: u64,
}

/// `SwitchIndicatorState` (chat-switch-indicator.tsx:24).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchIndicator {
    Idle,
    Pending,
    Slow(String),
    Stalled(String),
    Syncing(String),
    Failed(String),
}

impl Client {
    /// Whether a chat of agent `name` can be opened over this connection.
    pub fn can_open_agent(&self, name: &str) -> bool {
        self.agent_available(name) && (self.profile() == name || self.agent_account().is_some())
    }

    /// `trackProfileSwitch` (profile-switch-state.ts:23-29): a new pick clears any failure and,
    /// while its connection is not yet online, is the switch in flight.
    /// `now` is the UI executor's clock, so tests can advance it.
    pub fn begin_profile_switch(&mut self, profile: &str, now: Instant) {
        let key = profile.trim();
        let satisfied =
            self.phase == Phase::Online && self.profile().trim().eq_ignore_ascii_case(key);
        self.profile_switch.failure = None;
        if self.profile_switch.syncing.as_ref().is_some_and(|s| {
            key.is_empty() || satisfied || !s.profile.trim().eq_ignore_ascii_case(key)
        }) {
            self.profile_switch.syncing = None;
        }
        if self
            .profile_switch
            .pending_sync
            .as_ref()
            .is_some_and(|p| key.is_empty() || satisfied || !p.trim().eq_ignore_ascii_case(key))
        {
            self.profile_switch.pending_sync = None;
        }
        self.profile_switch.pending =
            (!key.is_empty() && self.phase != Phase::Online).then(|| PendingSwitch {
                profile: key.to_owned(),
                slot: self.slot,
                started: now,
            });
    }

    /// Settle the switch from the active connection: online clears it, lost turns it into the
    /// failure; a pick of another agent supersedes it (`invalidateProfileSwitch`, :59-66).
    /// Also clears `$hydrationSyncProfile` once the active profile gate matches
    /// (`sdk/index.ts:288-297`).
    pub fn settle_profile_switch(&mut self) {
        if self
            .profile_switch
            .failure
            .as_ref()
            .is_some_and(|(_, slot)| *slot != self.slot || self.phase == Phase::Online)
        {
            self.profile_switch.failure = None;
        }
        if let Some(s) = &self.profile_switch.syncing
            && self.phase == Phase::Online
        {
            let active = self.profile().trim();
            let tab_profile = self
                .tabs
                .get(self.selected)
                .map_or("", |t| t.profile.trim());
            let target = s.profile.trim();
            let matched = active.eq_ignore_ascii_case(target);
            let switched_away = !tab_profile.is_empty()
                && active.eq_ignore_ascii_case(tab_profile)
                && !tab_profile.eq_ignore_ascii_case(target);
            if matched || switched_away {
                self.profile_switch.syncing = None;
            }
        }
        let Some(p) = self.profile_switch.pending.clone() else {
            return;
        };
        if p.slot != self.slot {
            self.profile_switch.pending = None;
            return;
        }
        match self.phase {
            Phase::Online => self.profile_switch.pending = None,
            Phase::Lost => {
                self.profile_switch.pending = None;
                self.profile_switch.failure = Some((p.profile, p.slot));
            }
            Phase::Setup | Phase::Connecting => {}
        }
    }

    /// `beginHydrationBackgroundSync` (`sdk/index.ts:277-304`): raise the syncing pill for a
    /// paint-first wake and return its generation so only the owning timeout may clear it.
    pub fn begin_hydration_sync(&mut self, profile: &str, now: Instant) -> Option<u64> {
        let key = profile.trim();
        if key.is_empty() {
            return None;
        }
        if self.phase == Phase::Online && self.profile().trim().eq_ignore_ascii_case(key) {
            self.profile_switch.syncing = None;
            return None;
        }
        self.profile_switch.next_sync_gen += 1;
        let generation = self.profile_switch.next_sync_gen;
        self.profile_switch.syncing = Some(SyncingSwitch {
            profile: key.to_owned(),
            generation,
            started: now,
        });
        Some(generation)
    }

    /// `clearOwnBadge` (`sdk/index.ts:282-286`): clear only if this badge still owns the slot.
    pub fn clear_own_hydration_sync(&mut self, profile: &str, generation: u64) -> bool {
        if self.profile_switch.syncing.as_ref().is_some_and(|s| {
            s.generation == generation && s.profile.eq_ignore_ascii_case(profile.trim())
        }) {
            self.profile_switch.syncing = None;
            return true;
        }
        false
    }

    /// Drain a paint-first wake queued by `retain_history` or an active tab whose painted
    /// transcript is still waiting on a mismatched/offline profile gate (`sdk/index.ts:415-418`).
    pub fn take_hydration_sync_wake(&mut self) -> Option<String> {
        let pending = self.profile_switch.pending_sync.take();
        let tab = self.tabs.get(self.selected)?;
        let tab_profile = tab.profile.trim();
        let active = self.profile().trim();
        if let Some(p) = pending {
            let key = p.trim();
            let matches_tab = tab_profile.is_empty() || tab_profile.eq_ignore_ascii_case(key);
            let already_online = self.phase == Phase::Online && active.eq_ignore_ascii_case(key);
            if !key.is_empty() && matches_tab && !already_online {
                return Some(key.to_owned());
            }
        }
        let expect_history = tab.history.expected && tab.history.loading_tail();
        let history_painted = !tab.chat.rows.is_empty();
        if expect_history && history_painted {
            let profile_matches =
                self.phase == Phase::Online && active.eq_ignore_ascii_case(tab_profile);
            if !tab_profile.is_empty() && !profile_matches {
                return Some(tab_profile.to_owned());
            }
        }
        None
    }

    /// The failure strip's Retry: re-runs only the activation that failed (profile.ts:1214-1217).
    pub fn retry_profile_switch(&mut self, now: Instant) {
        let Some((profile, slot)) = self.profile_switch.failure.clone() else {
            return;
        };
        if slot != self.slot {
            self.profile_switch.failure = None;
            return;
        }
        // Desktop's `failure.retry` re-runs the activation unconditionally (profile.ts:1214-1217),
        // so redial even when the close reason is not one the silent backoff would retry;
        // otherwise the next settle turns the restarted switch straight back into a failure.
        if self.phase == Phase::Lost {
            self.recovery.reset_backoff();
            self.dial();
        }
        self.begin_profile_switch(&profile, now);
        if self.phase == Phase::Lost {
            self.settle_profile_switch();
        }
    }

    /// `dismissProfileSwitchFailure` (:68-70).
    pub fn dismiss_profile_switch_failure(&mut self) {
        self.profile_switch.failure = None;
    }

    /// `useSwitchStage` + the state line (chat-switch-indicator.tsx:30-59, 96).
    pub fn switch_indicator(&self, now: Instant) -> SwitchIndicator {
        if let Some((profile, slot)) = &self.profile_switch.failure
            && *slot == self.slot
        {
            return SwitchIndicator::Failed(profile.clone());
        }
        if let Some(p) = &self.profile_switch.pending
            && p.slot == self.slot
        {
            let elapsed = now.saturating_duration_since(p.started);
            return if elapsed >= SWITCH_STALLED {
                SwitchIndicator::Stalled(p.profile.clone())
            } else if elapsed >= SWITCH_SLOW {
                SwitchIndicator::Slow(p.profile.clone())
            } else {
                SwitchIndicator::Pending
            };
        }
        if let Some(s) = &self.profile_switch.syncing
            && now.saturating_duration_since(s.started) < HYDRATION_SYNC_TIMEOUT
        {
            return SwitchIndicator::Syncing(s.profile.clone());
        }
        SwitchIndicator::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn profile_switch_single_online_and_stages() {
        let (tx, _rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connection = Some(Connection {
            url: "http://127.0.0.1:1".into(),
            profile: "default".into(),
            ..Default::default()
        });
        let t0 = Instant::now();
        c.phase = Phase::Online;
        c.begin_profile_switch("default", t0);
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Idle);

        c.phase = Phase::Connecting;
        c.begin_profile_switch("lab", t0);
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Pending);
        assert_eq!(
            c.switch_indicator(t0 + SWITCH_SLOW),
            SwitchIndicator::Slow("lab".into())
        );
        assert_eq!(
            c.switch_indicator(t0 + SWITCH_STALLED),
            SwitchIndicator::Stalled("lab".into())
        );
        c.phase = Phase::Lost;
        c.settle_profile_switch();
        assert_eq!(
            c.switch_indicator(t0 + SWITCH_STALLED),
            SwitchIndicator::Failed("lab".into())
        );
        c.dismiss_profile_switch_failure();
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Idle);
    }

    #[test]
    fn profile_hydration_sync_trims_and_fences_generation() {
        let (tx, _rx) = unbounded_channel();
        let mut c = Client::new(tx);
        let t0 = Instant::now();
        let tok = c.begin_hydration_sync("  Lab  ", t0).expect("started");
        assert!(!c.clear_own_hydration_sync("Lab", tok + 1));
        assert!(!c.clear_own_hydration_sync("other", tok));
        assert!(c.clear_own_hydration_sync("  lab ", tok));
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Idle);

        let _tok2 = c.begin_hydration_sync("Lab", t0).expect("restarted");
        assert_eq!(
            c.switch_indicator(t0 + HYDRATION_SYNC_TIMEOUT),
            SwitchIndicator::Idle
        );
    }

    #[test]
    fn profile_switch_clears_stale_sync_pending_wake_and_failure_across_slots() {
        let (tx, _rx) = unbounded_channel();
        let mut c = Client::new(tx);
        let t0 = Instant::now();
        c.tools_test_owner(1, "alpha");
        c.phase = Phase::Connecting;
        assert!(c.begin_hydration_sync("alpha", t0).is_some());
        c.profile_switch.pending_sync = Some("alpha".into());

        // Switching to a different already-online profile clears stale alpha sync & wake.
        c.tools_test_owner(2, "beta");
        c.phase = Phase::Online;
        c.begin_profile_switch("beta", t0);
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Idle);
        assert!(c.profile_switch.pending_sync.is_none());

        // Failure on slot 2 does not leak onto slot 0, and settle clears it.
        c.phase = Phase::Connecting;
        c.begin_profile_switch("beta", t0);
        c.phase = Phase::Lost;
        c.settle_profile_switch();
        assert_eq!(
            c.switch_indicator(t0),
            SwitchIndicator::Failed("beta".into())
        );

        c.tools_test_owner(0, "default");
        c.phase = Phase::Online;
        assert_eq!(c.switch_indicator(t0), SwitchIndicator::Idle);
        c.settle_profile_switch();
        assert!(c.profile_switch.failure.is_none());

        // Stale pending_sync for another profile is dropped when taking hydration wake.
        c.profile_switch.pending_sync = Some("alpha".into());
        assert_eq!(c.take_hydration_sync_wake(), None);
        assert!(c.profile_switch.pending_sync.is_none());

        // Matching pending_sync for the selected offline tab is still returned.
        c.tools_test_owner(3, "gamma");
        c.phase = Phase::Connecting;
        c.profile_switch.pending_sync = Some("gamma".into());
        assert_eq!(c.take_hydration_sync_wake(), Some("gamma".into()));
    }

    #[test]
    fn retry_profile_switch_stays_failed_when_dial_cannot_start() {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        let t0 = Instant::now();
        c.tools_test_owner(1, "alpha");
        c.one_use = true;
        c.phase = Phase::Connecting;
        c.begin_profile_switch("alpha", t0);
        c.phase = Phase::Lost;
        c.settle_profile_switch();
        c.retry_profile_switch(t0);
        assert_eq!(
            c.switch_indicator(t0),
            SwitchIndicator::Failed("alpha".into())
        );
        assert!(rx.try_recv().is_err());
        c.one_use = false;
        drop(rx);
        c.retry_profile_switch(t0);
        assert_eq!(
            c.switch_indicator(t0),
            SwitchIndicator::Failed("alpha".into())
        );
    }
}
