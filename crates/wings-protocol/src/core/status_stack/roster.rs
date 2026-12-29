//! Per-profile live work roster polling and status-stack `Client` helpers.
use super::BackgroundState;
use serde_json::Value;
use std::collections::HashMap;

/// Desktop `use-live-work-roster.ts:31`: interval tick and per-request timeout.
pub const ROSTER_POLL: std::time::Duration = std::time::Duration::from_secs(10);
/// Desktop `use-live-work-roster.ts:36`.
const ROSTER_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// One roster source (Desktop `RosterSource` + its `inFlight` / `unsupported` /
/// `backoff` bookkeeping, `use-live-work-roster.ts:44-49,182-187`), keyed by the
/// agent profile whose sidebar rows it answers for.
#[derive(Debug, Default)]
pub struct ProfileRoster {
    /// Stored session id -> live work (`setLiveWorkRosterSource`).
    pub entries: HashMap<String, crate::core::subagents::LiveWorkEntry>,
    /// The one outstanding read: (rpc id, sent at, socket slot it rides).
    in_flight: Option<(u64, std::time::Instant, u64)>,
    unsupported: bool,
    failures: u32,
    until: Option<std::time::Instant>,
    pub(in crate::core) revision: u64,
    pub(in crate::core) updated_at: Option<std::time::Instant>,
    /// When the read behind `entries` was sent; `None` while there is no answer to go by.
    pub(in crate::core) asked_at: Option<std::time::Instant>,
}

impl ProfileRoster {
    /// Whether `entries` is an answer: a chat it does not name has no work.
    pub const fn answered(&self) -> bool {
        self.asked_at.is_some()
    }

    fn drop_rows(&mut self) {
        self.entries.clear();
        self.asked_at = None;
    }

    /// Drops an orphaned `in_flight` handle when root reconnect discards pending RPCs.
    pub(crate) fn clear_in_flight_on_connect(&mut self) {
        self.in_flight = None;
    }

    /// A missing method marks the source unsupported and drops rows immediately;
    /// transient failures back off `POLL_MS * 2^failures` (max 5 min) and clear
    /// rows only after `>= 2` consecutive failures (keeping dots across a single timeout).
    /// `at` is when the failure was seen (a timeout); an error reply counts from
    /// its send time.
    fn fail(&mut self, message: &str, at: Option<std::time::Instant>) {
        let sent = self.in_flight.take().map(|(_, sent, _)| sent);
        let lower = message.to_ascii_lowercase();
        if lower.contains("method not found")
            || lower.contains("method-not-found")
            || lower.contains("unknown method")
            || lower.contains("no such method")
            || lower.contains("-32601")
            || lower.contains("unsupported")
        {
            self.unsupported = true;
            self.drop_rows();
            return;
        }
        self.failures = self.failures.saturating_add(1);
        if self.unsupported || self.failures >= 2 {
            self.drop_rows();
        }
        let wait = ROSTER_POLL
            .saturating_mul(1u32 << self.failures.min(16))
            .min(ROSTER_MAX_BACKOFF);
        self.until = at.or(sent).map(|from| from + wait);
    }
}

impl crate::core::Client {
    /// Live work for one profile's rows (`$liveWorkRoster[source]`).
    pub fn profile_roster(
        &self,
        profile: &str,
    ) -> Option<&HashMap<String, crate::core::subagents::LiveWorkEntry>> {
        self.profile_rosters.get(profile).map(|r| &r.entries)
    }

    /// Owner-scoped live work lookup so sibling gateways never mask or duplicate a turn.
    pub fn profile_roster_for_owner(
        &self,
        conn: Option<&str>,
        profile: &str,
    ) -> Option<HashMap<String, crate::core::subagents::LiveWorkEntry>> {
        self.profile_roster_owner(conn, profile)
    }

    /// Resolves live work for `tab` strictly under `conn` when supplied.
    pub fn roster_entry_for_tab_owner(
        &self,
        tab: &crate::core::Tab,
        conn: Option<&str>,
    ) -> Option<crate::core::subagents::LiveWorkEntry> {
        self.roster_entry_for_tab_owner_impl(tab, conn)
    }

    /// Resolve aggregated live work for `tab` across `stored`, `id`, and known lineage
    /// aliases, checking `profile_rosters` first and falling back to the tab slot's
    /// `live_work_roster`.
    pub fn roster_entry_for_tab(
        &self,
        tab: &crate::core::Tab,
    ) -> Option<crate::core::subagents::LiveWorkEntry> {
        crate::core::subagents::roster_entry_for_tab(self, tab)
    }

    /// Profiles with a socket in this window (active first, then parked), whose
    /// rows the sidebar can show.
    pub fn socket_profiles(&self, out: &mut Vec<String>) {
        let active = self.profile();
        if !active.is_empty() && !out.iter().any(|p| p == active) {
            out.push(active.to_owned());
        }
        for parked in self.parked.values() {
            if let Some(c) = parked.connection.as_ref()
                && !c.profile.is_empty()
                && !out.contains(&c.profile)
            {
                out.push(c.profile.clone());
            }
        }
    }

    /// True once every known roster source answered "method not found".
    pub fn rosters_unsupported(&self) -> bool {
        !self.profile_rosters.is_empty() && self.profile_rosters.values().all(|r| r.unsupported)
    }

    /// Read the active agent's roster only (kept for the focus/connect paths that
    /// predate per-profile sources).
    pub fn refresh_live_work_roster(&mut self) {
        let profile = self.profile().to_owned();
        self.read_roster_source(&profile, std::time::Instant::now());
    }

    fn drop_pending_rpc(&mut self, rpc_id: u64, via: u64) {
        if via == self.slot {
            self.pending.remove(&rpc_id);
        } else if let Some(parked) = self.parked.get_mut(&via) {
            parked.pending.remove(&rpc_id);
        }
    }

    /// Desktop `use-live-work-roster.ts:222-261` `refresh`: one `subagent.roster`
    /// read per profile the sidebar shows rows for; sources whose rows left the
    /// sidebar stop contributing (:240-245).
    pub fn refresh_live_work_rosters(&mut self, profiles: &[String], now: std::time::Instant) {
        let mut stale_rpcs = Vec::new();
        self.profile_rosters.retain(|key, source| {
            let keep = profiles.iter().any(|p| p == key);
            if !keep && let Some((rpc_id, _, via)) = source.in_flight {
                stale_rpcs.push((rpc_id, via));
            }
            keep
        });
        for (rpc_id, via) in stale_rpcs {
            self.drop_pending_rpc(rpc_id, via);
        }
        for profile in profiles {
            self.read_roster_source(profile, now);
        }
    }

    pub fn root_online(&self) -> bool {
        if self.slot == 0 {
            self.phase == crate::core::Phase::Online
        } else {
            self.parked
                .get(&0)
                .is_some_and(|p| p.phase == crate::core::Phase::Online)
        }
    }

    /// Narrow read accessor for the active owner's approval mode.
    /// Merge note: rewire this single method to visual-settings round 9's per-owner store accessor.
    pub fn active_approval_mode(&self) -> Option<&'static str> {
        self.approval_mode
    }

    /// The socket a profile's `subagent.roster` read rides: its own online socket.
    /// `transport::scope` rejects non-`groups.*` RPCs whose `profile` differs from
    /// the socket's bound profile, so sibling profiles must ride their own slot.
    fn roster_route(&self, profile: &str) -> Option<u64> {
        if self.profile() == profile {
            return (self.phase == crate::core::Phase::Online).then_some(self.slot);
        }
        self.parked
            .values()
            .find(|p| {
                p.phase == crate::core::Phase::Online
                    && p.connection.as_ref().is_some_and(|c| c.profile == profile)
            })
            .map(|p| p.slot)
    }

    /// One source read (`use-live-work-roster.ts:189-220,247-259`): at most one in
    /// flight per profile, a one-tick request timeout, and the failure backoff.
    fn read_roster_source(&mut self, profile: &str, now: std::time::Instant) {
        if profile.is_empty() {
            return;
        }
        if !self.profile_rosters.contains_key(profile) {
            self.profile_rosters
                .insert(profile.to_owned(), ProfileRoster::default());
        }
        let mut timed_out = None;
        {
            let Some(source) = self.profile_rosters.get_mut(profile) else {
                return;
            };
            if let Some((old_id, sent, via)) = source.in_flight {
                if now.saturating_duration_since(sent) < ROSTER_POLL {
                    return;
                }
                source.fail("timed out", Some(now));
                timed_out = Some((old_id, via));
            }
        }
        if let Some((old_id, via)) = timed_out {
            self.drop_pending_rpc(old_id, via);
        }
        let Some(source) = self.profile_rosters.get(profile) else {
            return;
        };
        if source.unsupported || source.until.is_some_and(|until| now < until) {
            return;
        }
        let Some(target) = self.roster_route(profile) else {
            return;
        };
        let old = self.slot;
        if !self.activate(target) {
            return;
        }
        let before = self.next_id;
        self.rpc(
            crate::core::Action::SubagentRoster(profile.to_owned()),
            "subagent.roster",
            serde_json::json!({}),
        );
        let sent = (self.next_id != before && self.pending.contains_key(&self.next_id))
            .then_some(self.next_id);
        self.activate(old);
        if let (Some(id), Some(source)) = (sent, self.profile_rosters.get_mut(profile)) {
            source.in_flight = Some((id, now, target));
        }
    }

    /// A source's reply (`setLiveWorkRosterSource`). A reply for a pruned source or
    /// a superseded read is dropped (`use-live-work-roster.ts:202-205`).
    pub(in crate::core) fn roster_reply(&mut self, rpc_id: u64, profile: &str, v: &Value) {
        if v.get("profile").is_some_and(|p| p != profile)
            || v["sessions"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r.get("profile").is_some_and(|p| p != profile))
            })
        {
            return;
        }
        let Some(source) = self.profile_rosters.get_mut(profile) else {
            return;
        };
        if source.in_flight.map(|(id, _, _)| id) != Some(rpc_id) {
            return;
        }
        let now = std::time::Instant::now();
        source.asked_at = source.in_flight.take().map(|(_, sent, _)| sent);
        source.failures = 0;
        source.until = None;
        source.entries = crate::core::subagents::parse_live_work_roster(v);
        source.revision = source.revision.saturating_add(1);
        source.updated_at = Some(now);
        // Backstop (`use-subagent-snapshot.ts:114-122`, `use-background-process-sync.ts:90-98`):
        // live work reported for an open tab that hasn't hydrated it yet marks it dirty.
        let updates: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.profile == profile)
            .map(|(ix, tab)| {
                let entry = self.roster_entry_for_tab(tab);
                let has_running = tab.chat.status_stack.background.iter().any(|b| {
                    b.state == BackgroundState::Running
                        && !tab.chat.status_stack.dismissed_background.contains(&b.id)
                });
                let has_live_sub = tab.chat.subagents.iter().any(|s| s.status.is_live());
                let bg = entry.as_ref().map_or(0, |e| e.background);
                let subs = entry.as_ref().map_or(0, |e| e.subagents);
                let pending_bg = self.has_pending_process_list(tab.slot, tab.view_id, tab.binding);
                (
                    ix,
                    tab.slot,
                    tab.chat.stored.clone(),
                    tab.chat.id.clone(),
                    has_running,
                    has_live_sub,
                    subs,
                    bg,
                    pending_bg,
                )
            })
            .collect();
        for (ix, slot, stored, runtime, has_running, has_live_sub, subs, bg, pending_bg) in updates
        {
            if bg == 0 && !has_running {
                self.prune_held_background_if_idle(slot, &stored, &runtime, now);
            }
            if runtime.is_empty() {
                continue;
            }
            if subs > 0 && !has_live_sub {
                self.tabs[ix].runstate_dirty = true;
            }
            if (bg > 0) != has_running && !(bg > 0 && pending_bg) {
                self.tabs[ix].chat.process_refresh_needed = true;
            }
        }
    }

    /// The current socket (`self.slot`) just dropped. Desktop's roster effect
    /// depends on the primary gateway state only (`use-live-work-roster.ts:163-167,
    /// 169-177,303`):
    /// - When the **primary** (`slot == 0`) drops, the effect cancels and clears
    ///   `$liveWorkRoster` (discarding backoff) until reconnect re-reads it.
    /// - When a **secondary** (`slot != 0`) drops, the effect stays active, so a
    ///   failed read hits `catch` (:206-216): `failures` increments, `until` backs
    ///   off `min(POLL_MS * 2^failures, MAX_BACKOFF_MS)`, and that source's rows
    ///   clear via `setLiveWorkRosterSource(key, null)`. An idle drop while the
    ///   primary is down also clears that profile's stale rows even if another
    ///   secondary remains online; if no socket remains open, every source's rows
    ///   clear.
    pub(in crate::core) fn roster_transport_lost(&mut self) {
        let slot = self.slot;
        self.hold_running_background_for_slot(slot, std::time::Instant::now());
        for tab in &mut self.tabs {
            if tab.slot == slot {
                tab.chat.status_stack.control.pending_action = None;
                tab.chat.status_stack.background.clear();
                tab.chat.status_stack.dismissed_background.clear();
                tab.process_list = Default::default();
                tab.chat.subagent_controls.clear_pending();
            }
        }
        if slot == 0 {
            let stale: Vec<(u64, u64)> = self
                .profile_rosters
                .values()
                .filter_map(|s| s.in_flight.map(|(id, _, via)| (id, via)))
                .collect();
            self.profile_rosters.clear();
            for (rpc_id, via) in stale {
                self.drop_pending_rpc(rpc_id, via);
            }
            return;
        }
        let any_open = self.phase == crate::core::Phase::Online
            || self
                .parked
                .values()
                .any(|p| p.phase == crate::core::Phase::Online);
        let dropped_profile = self.profile().to_owned();
        for (profile, source) in &mut self.profile_rosters {
            if source.in_flight.is_some_and(|(_, _, via)| via == slot) {
                source.fail("socket closed", None);
                source.drop_rows();
            } else if !dropped_profile.is_empty() && profile == &dropped_profile {
                source.drop_rows();
            }
            if !any_open {
                source.drop_rows();
            }
        }
    }

    pub(in crate::core) fn roster_failed(&mut self, profile: &str, message: &str) {
        if let Some(source) = self.profile_rosters.get_mut(profile)
            && source.in_flight.is_some()
        {
            source.fail(message, None);
        }
    }

    /// Hydrate / poll live subagents for a session (`subagent.list`, Desktop `use-subagent-snapshot.ts:43`).
    pub fn refresh_subagents(&mut self, view_id: u64) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| {
            if c.phase != crate::core::Phase::Online
                || c.chat.id.is_empty()
                || c.chat.subagent_list_failures >= 3
            {
                return;
            }
            let sid = c.chat.id.clone();
            let binding = c.binding;
            let rev = c.chat.subagent_rev;
            let view = c.view_id;
            if c.pending.values().any(|p| {
                p.owner == Some(view)
                    && matches!(p.action, crate::core::Action::SubagentList(b, _) if b == binding)
            }) {
                return;
            }
            if c.rpc_sent(
                crate::core::Action::SubagentList(binding, rev),
                "subagent.list",
                serde_json::json!({ "session_id": sid }),
            ) {
                c.runstate_dirty = false;
            }
        });
    }

    /// True when `view_id`'s tab has `runstate_dirty` set (e.g. a roster poll reported
    /// live subagents before the tab hydrated them).
    pub fn runstate_dirty(&self, view_id: u64) -> bool {
        self.index_of(view_id)
            .is_some_and(|ix| self.tabs[ix].runstate_dirty)
    }

    /// Clear `runstate_dirty` on `view_id`'s tab without issuing an RPC.
    pub fn clear_runstate_dirty(&mut self, view_id: u64) {
        if let Some(ix) = self.index_of(view_id) {
            self.tabs[ix].runstate_dirty = false;
        }
    }

    /// If `view_id`'s tab is marked `runstate_dirty`, issue `refresh_subagents` and
    /// return `true` when the RPC was queued (clearing `runstate_dirty`).
    pub fn refresh_subagents_if_dirty(&mut self, view_id: u64) -> bool {
        if !self.runstate_dirty(view_id) {
            return false;
        }
        self.refresh_subagents(view_id);
        !self.runstate_dirty(view_id)
    }

    /// Desktop `use-subagent-snapshot.ts:81-86` `retry` (window focus): clear the
    /// failure latch, then re-read `subagent.list` (still skipped while one is in flight).
    pub fn retry_subagents(&mut self, view_id: u64) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        self.with_tab(tab_ix, |c| c.chat.subagent_list_failures = 0);
        self.refresh_subagents(view_id);
    }

    pub fn refresh_background_processes(&mut self, view_id: u64) {
        let _ = self.try_refresh_background_processes(view_id);
    }

    pub(in crate::core) fn process_kill_receipt(&mut self, binding: u64, pid: String, v: &Value) {
        if self.binding != binding || !self.in_scope(v) {
            return;
        }
        if v["status"] == "error" {
            let msg = match v["error"].as_str().unwrap_or("") {
                "" => "error",
                m => m,
            };
            self.failed(crate::core::Action::ProcessKill(binding, pid), msg);
        } else {
            self.dismiss_background_current(&pid);
        }
        let vid = self.view_id;
        self.pending.retain(|_, p| {
            !(p.owner == Some(vid)
                && matches!(p.action, crate::core::Action::ProcessList(b) if b == binding))
        });
        self.refresh_background_processes(vid);
    }

    pub fn stop_background_process(&mut self, view_id: u64, process_id: &str) {
        let Some(tab_ix) = self.index_of(view_id) else {
            return;
        };
        let pid = process_id.to_owned();
        self.with_tab(tab_ix, |c| {
            if c.phase != crate::core::Phase::Online || c.chat.id.is_empty() || pid.is_empty() {
                return;
            }
            if c.is_process_list_gone_current() {
                c.dismiss_background_current(&pid);
                return;
            }
            let sid = c.chat.id.clone();
            let binding = c.binding;
            c.rpc(
                crate::core::Action::ProcessKill(binding, pid.clone()),
                "process.kill",
                serde_json::json!({ "process_id": pid, "session_id": sid }),
            );
        });
    }

    pub fn dismiss_background_process(&mut self, view_id: u64, process_id: &str) {
        if let Some(tab_ix) = self.index_of(view_id) {
            self.tabs[tab_ix]
                .chat
                .status_stack
                .dismiss_background(process_id);
            self.cancel_finished_deadline_for_tab(tab_ix, process_id);
            self.sync_held_background_for_tab(tab_ix, std::time::Instant::now());
        }
    }

    pub fn dismiss_preview_artifact(&mut self, view_id: u64, preview_id: &str) {
        if let Some(tab_ix) = self.index_of(view_id) {
            self.tabs[tab_ix]
                .chat
                .status_stack
                .dismiss_preview(preview_id);
        }
    }
}

#[cfg(test)]
#[path = "roster_state_tests.rs"]
mod roster_state_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Command, Connection, Event};
    use crate::core::{Action, Client, Phase};
    use serde_json::json;
    use std::time::Instant;
    use tokio::sync::mpsc::unbounded_channel;

    fn online_client(profile: &str) -> (Client, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let (tx, mut rx) = unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1:1".into(),
            token: "tok".into(),
            oauth: false,
            profile: profile.into(),
        });
        c.event(Event::Connecting(String::new()));
        c.event(Event::Connected);
        while rx.try_recv().is_ok() {}
        (c, rx)
    }

    #[test]
    fn status_stack_roster_routes_to_own_socket_and_clears_on_drop() {
        let (mut c, mut rx) = online_client("default");
        let roster_id = *c
            .pending
            .iter()
            .find(|(_, p)| matches!(p.action, Action::Roster))
            .unwrap()
            .0;
        c.event(Event::Result {
            id: roster_id,
            result: Ok(json!({"profiles": [
                {"name": "default", "last_session": null, "worker_session": null, "canonical_session": null},
                {"name": "lab", "last_session": null, "worker_session": null, "canonical_session": null}
            ]})),
        });
        let now = Instant::now();
        // Before `lab` has a socket, only `default` is polled (never cross-profile on root).
        let both = vec!["default".to_string(), "lab".to_string()];
        c.refresh_live_work_rosters(&both, now);
        let mut methods = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { method, params, .. } = cmd {
                methods.push((method, params));
            }
        }
        assert_eq!(
            methods,
            vec![("subagent.roster".into(), json!({"profile": "default"}))]
        );

        // Fork `lab` and bring it online.
        assert!(c.new_agent_tab("lab"));
        let mut forked = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Fork { slot, commands } = cmd {
                forked = Some((slot, commands));
            }
        }
        let (lab_slot, mut child_rx) = forked.expect("child fork");
        c.event(Event::Agent {
            slot: lab_slot,
            event: Box::new(Event::Connecting(String::new())),
        });
        c.event(Event::Agent {
            slot: lab_slot,
            event: Box::new(Event::Connected),
        });
        while child_rx.try_recv().is_ok() {}
        let lab_only = vec!["lab".to_string()];
        c.refresh_live_work_rosters(&lab_only, now);
        assert!(rx.try_recv().is_err(), "root must not carry lab roster");
        let lab_rpc = match child_rx.try_recv().expect("lab rpc") {
            Command::Rpc { id, method, params } => {
                assert_eq!(method, "subagent.roster");
                assert_eq!(params, json!({"profile": "lab"}));
                id
            }
            _ => panic!("unexpected command"),
        };
        c.event(Event::Agent {
            slot: lab_slot,
            event: Box::new(Event::Result {
                id: lab_rpc,
                result: Ok(json!({"sessions": [{"session_id": "s1", "subagents": 1}]})),
            }),
        });
        assert!(
            c.profile_roster("lab")
                .is_some_and(|m| m.contains_key("s1"))
        );
        // Late error after completion (in_flight == None) does not clear or back off.
        c.roster_failed("lab", "stale");
        assert!(
            c.profile_roster("lab")
                .is_some_and(|m| m.contains_key("s1"))
        );

        // Dropping `lab` clears its stale roster even while root (`default`) stays online.
        c.event(Event::Agent {
            slot: lab_slot,
            event: Box::new(Event::Disconnected("gone".into())),
        });
        assert!(c.root_online());
        assert!(c.profile_roster("lab").is_none_or(|m| m.is_empty()));
    }

    #[test]
    fn roster_timeout_retires_pending_rpc_and_rejects_foreign_profile() {
        let (mut c, mut rx) = online_client("default");
        let t0 = Instant::now();
        let profs = vec!["default".to_string()];
        c.refresh_live_work_rosters(&profs, t0);
        let rpc1 = match rx.try_recv().expect("rpc1") {
            Command::Rpc { id, method, .. } => {
                assert_eq!(method, "subagent.roster");
                id
            }
            _ => panic!("expected rpc"),
        };
        assert!(c.pending.contains_key(&rpc1));

        // Timing out at t0 + 10s clears rpc1 from pending so a late error cannot kill a retry.
        c.refresh_live_work_rosters(&profs, t0 + ROSTER_POLL);
        assert!(!c.pending.contains_key(&rpc1));
        assert!(rx.try_recv().is_err(), "backed off after timeout");

        // Backoff after 1 failure is 20s (until t0 + 30s).
        c.refresh_live_work_rosters(&profs, t0 + ROSTER_POLL * 3);
        let rpc2 = match rx.try_recv().expect("rpc2") {
            Command::Rpc { id, .. } => id,
            _ => panic!("expected rpc"),
        };
        // Late error for timed-out rpc1 must not cancel rpc2.
        c.event(Event::Result {
            id: rpc1,
            result: Err("late timeout".into()),
        });
        // Foreign profile payload is ignored.
        c.roster_reply(
            rpc2,
            "default",
            &json!({"profile": "other", "sessions": [{"session_id": "bad", "subagents": 1}]}),
        );
        assert!(c.profile_roster("default").is_some_and(HashMap::is_empty));
        // Valid rpc2 reply lands intact.
        c.event(Event::Result {
            id: rpc2,
            result: Ok(json!({"sessions": [{"session_id": "ok", "subagents": 1}]})),
        });
        assert!(
            c.profile_roster("default")
                .is_some_and(|m| m.contains_key("ok"))
        );

        // Pruning a profile drops its in-flight pending RPC.
        c.refresh_live_work_rosters(&profs, t0 + ROSTER_POLL * 4);
        let rpc3 = match rx.try_recv().expect("rpc3") {
            Command::Rpc { id, .. } => id,
            _ => panic!("expected rpc"),
        };
        c.refresh_live_work_rosters(&[], t0 + ROSTER_POLL * 4);
        assert!(!c.pending.contains_key(&rpc3));

        // Missing-method variants mark rosters_unsupported.
        for msg in ["method-not-found", "no such method"] {
            c.refresh_live_work_rosters(&profs, t0 + ROSTER_POLL * 5);
            let _ = rx.try_recv();
            c.roster_failed("default", msg);
            assert!(c.rosters_unsupported(), "{msg}");
            c.refresh_live_work_rosters(&[], t0 + ROSTER_POLL * 5);
        }
    }

    #[test]
    fn roster_hardening_row_scope_subagent_owner_and_pending_action_reset() {
        let (mut c, mut rx) = online_client("default");
        c.set_agents_for_test(vec!["default".into(), "lab".into()]);
        c.chat.id = "s1".into();
        let v0 = c.view_id;
        c.new_tab();
        c.chat.id = "s2".into();
        c.refresh_subagents(v0);
        c.refresh_subagents(c.view_id);
        assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).count(), 2);

        let t0 = Instant::now();
        c.refresh_live_work_rosters(&["default".into()], t0);
        let Command::Rpc { id: rid, .. } = rx.try_recv().unwrap() else {
            panic!()
        };
        let foreign =
            json!({"sessions": [{"session_id": "x", "profile": "other", "subagents": 1}]});
        c.roster_reply(rid, "default", &foreign);
        assert!(c.profile_roster("default").is_some_and(HashMap::is_empty));

        c.select(0);
        assert!(c.new_agent_tab("lab"));
        let (lab_slot, _lab_rx) = match rx.try_recv().unwrap() {
            Command::Fork { slot, commands } => (slot, commands),
            _ => panic!(),
        };
        c.phase = Phase::Online;
        c.refresh_live_work_rosters(&["lab".into()], t0);
        assert_eq!(c.pending.len(), 1);
        c.select(0);
        c.run_session_control_action(v0, "goal.pause", Value::Null);
        fn ctl(cl: &Client) -> Option<&str> {
            cl.tabs[0]
                .chat
                .status_stack
                .control
                .pending_action
                .as_deref()
        }
        assert_eq!(ctl(&c), Some("goal.pause"));
        c.event(Event::Disconnected("drop".into()));
        assert!(ctl(&c).is_none() && c.parked[&lab_slot].pending.is_empty());

        c.phase = Phase::Online;
        drop(rx);
        c.run_session_control_action(v0, "goal.pause", Value::Null);
        assert!(ctl(&c).is_none());
    }
}
