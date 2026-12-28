//! One immutable profile per socket. The native wire does not promise profile
//! or subscription tags on live frames, gaps, cancellations or reverse calls.
//! Keep socket state independent; only tabs, history workers, IDs and the
//! presentation cursor belong to the window. No profile owns another's RPCs.
use super::*;
pub(super) const MAX_AGENT_ROSTER: usize = 1_024;

/// Server-provided visual appearance parsed from one `profiles.list` row.
///
/// On `c78524ca`, `profiles.list` (`tui_gateway/methods_profiles.py`,
/// `gateway/session_group_controls.py::_profiles`) emits `has_avatar` (fetched
/// via `profiles.get_asset`) and `ui_meta["hermes-bots"]` (`color`, `shape`,
/// `image`, `imageKind`). `icon`/`emoji`/`avatar_url` are kept when supplied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentAppearance {
    pub avatar_mask: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub emoji: Option<String>,
    pub avatar_url: Option<String>,
    pub has_avatar: bool,
    pub image_kind: Option<String>,
}

fn first_trimmed(values: &[&Value]) -> Option<String> {
    values
        .iter()
        .filter_map(|v| v.as_str().map(str::trim))
        .find(|s| !s.is_empty())
        .map(str::to_owned)
}

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name.trim() == name
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

impl AgentAppearance {
    /// Returns `true` when no appearance field or `has_avatar` flag is set.
    pub fn is_empty(&self) -> bool {
        !self.has_avatar
            && self.avatar_mask.is_none()
            && self.color.is_none()
            && self.icon.is_none()
            && self.emoji.is_none()
            && self.avatar_url.is_none()
            && self.image_kind.is_none()
    }

    /// Parse appearance metadata from one `profiles.list` row, or `None` if empty.
    pub fn from_profile_row(row: &Value) -> Option<Self> {
        let bot = &row["ui_meta"]["hermes-bots"];
        let appearance = Self {
            avatar_mask: first_trimmed(&[
                &bot["avatar_mask"],
                &bot["shape"],
                &bot["mask"],
                &row["avatar_mask"],
                &row["shape"],
                &row["mask"],
            ]),
            color: first_trimmed(&[&bot["color"], &row["color"]]),
            icon: first_trimmed(&[&bot["icon"], &row["icon"]]),
            emoji: first_trimmed(&[&bot["emoji"], &row["emoji"]]),
            avatar_url: first_trimmed(&[
                &bot["avatar_url"],
                &bot["image"],
                &row["avatar_url"],
                &row["avatar"],
                &row["image"],
            ]),
            has_avatar: row["has_avatar"] == true,
            image_kind: first_trimmed(&[&bot["imageKind"], &bot["image_kind"]]),
        };
        (!appearance.is_empty()).then_some(appearance)
    }
}

/// Parse non-empty `AgentAppearance` entries keyed by wire profile `name` from a
/// `profiles.list` result, applying the same name validation and duplicate-name
/// rejection as `Client::roster`. Metadata-only discovered rows (without session
/// fields) are kept here so their `has_avatar`/`ui_meta` fields are not dropped.
pub fn parse_profile_appearances(v: &Value) -> HashMap<String, AgentAppearance> {
    let Some(rows) = v["profiles"].as_array() else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut duplicate = std::collections::HashSet::new();
    for row in rows.iter().take(MAX_AGENT_ROSTER) {
        let name = field(row, "name");
        if !valid_profile_name(name) {
            continue;
        }
        if !seen.insert(name) {
            duplicate.insert(name);
            continue;
        }
        if let Some(appearance) = AgentAppearance::from_profile_row(row) {
            out.insert(name.to_owned(), appearance);
        }
    }
    out.retain(|name, _| !duplicate.contains(name.as_str()));
    out
}
/// Build `profiles.get_asset` RPC params for a profile's uploaded `avatar`.
pub fn profile_avatar_asset_params(name: &str) -> Option<Value> {
    valid_profile_name(name).then(|| json!({"name": name, "asset": "avatar"}))
}
// A single field list constructs and swaps each slot's projection without copying its data.
macro_rules! projection {
    ($($key:ident: $ty:ty,)*) => {
        pub(super) struct Parked { $(pub(super) $key: $ty,)* modern: bool }
        impl Parked {
            pub(super) fn from(c: Client) -> Self { Self { $($key: c.$key,)* modern:c.reader.modern } }
            fn exchange(&mut self,c:&mut Client) {
                $(std::mem::swap(&mut self.$key,&mut c.$key);)*
                std::mem::swap(&mut self.modern,&mut c.reader.modern);
            }
        }
    };
}
projection! {
    slot: u64,
    mail: mail::Mail,
    tx: Tx,
    connection: Option<Connection>,
    next_directory: Option<ProjectDirectory>,
    phase: Phase,
    approval_revision: u64,
    approval_mode: Option<&'static str>,
    pending_starts: usize,
    recovery: recovery::Recovery,
    one_use: bool,
    pending: HashMap<u64, Pending>,
    sessions: Vec<Session>,
    session_extras: HashMap<String, SessionExtras>,
    live_work_roster: HashMap<String, subagents::LiveWorkEntry>,
    live_work_roster_at: Option<std::time::Instant>,
    roster_unsupported: bool,
    list_failed: bool,
    list_settled: bool,
    list_requested: bool,
    storage_corrupt: Option<String>,
    sidebar_epoch: uuid::Uuid,
    sidebar_revision: u64,
    refresh_pending: bool,
    replace_list: bool,
    cursor: String,
    search: String,
    query: String,
    models: Vec<Model>,
    model_catalog: Vec<CatalogProvider>,
    default_model: Model,
    effort_catalog: effort::Catalog,
    default_effort: &'static str,
    daybreak: bool,
    early: Vec<(u64, Event)>,
    remote_calls: Vec<remote_slots::RemoteCall>,
}
impl Client {
    #[cfg(test)]
    pub fn tools_test_owner(&mut self, slot: u64, profile: &str) {
        self.slot = slot;
        self.tabs[0].slot = slot;
        self.tabs[0].profile = profile.into();
        self.connection = Some(Connection {
            url: "wss://host.invalid/alpha/api/ws".into(),
            profile: profile.into(),
            ..Default::default()
        });
    }
    pub fn agent_slot(&self) -> u64 {
        self.slot
    }
    pub fn primary_agent(&self) -> bool {
        self.slot == 0
    }
    pub fn agent_profiles(&self) -> &[String] {
        &self.agents
    }
    pub fn profile_appearance(&self, profile: &str) -> Option<&AgentAppearance> {
        self.profile_appearances.get(profile)
    }
    pub fn profile_appearances(&self) -> &HashMap<String, AgentAppearance> {
        &self.profile_appearances
    }
    #[cfg(test)]
    pub fn set_agents_for_test(&mut self, agents: Vec<String>) {
        self.agents = agents;
    }
    #[cfg(test)]
    pub fn set_owner_state_for_test(
        &mut self,
        window_phase: Phase,
        secondary: bool,
        owner_phase: Phase,
        mode: Option<&'static str>,
    ) {
        if secondary {
            let mut primary = if self.slot == 0 {
                let (mut other, mut cn) = (Client::new(self.tx.clone()), Connection::default());
                (cn.url, cn.profile) = ("wss://host.invalid/beta/api/ws".into(), "beta".into());
                (other.slot, other.connection) = (1, Some(cn));
                let mut parked = Parked::from(other);
                parked.exchange(self);
                parked
            } else {
                self.parked.remove(&0).expect("parked primary slot 0")
            };
            primary.phase = window_phase;
            self.parked.insert(0, primary);
        } else if self.slot != 0 {
            let mut primary = self.parked.remove(&0).expect("parked primary slot 0");
            primary.exchange(self);
            self.parked.insert(primary.slot, primary);
        }
        (self.phase, self.approval_mode) =
            (if secondary { owner_phase } else { window_phase }, mode);
    }
    #[cfg(test)]
    pub fn set_test_agents(&mut self, names: Vec<String>) {
        self.agents = names;
    }
    pub fn agent_available(&self, name: &str) -> bool {
        self.agents.iter().any(|p| p == name) || self.remote_slot(name).is_some()
    }
    // Profile discovery and group delivery use the gateway socket, not OAuth REST.
    // A reusable session token can open sibling sockets; a one-use ticket cannot.
    pub(super) fn agent_account(&self) -> Option<&Connection> {
        self.connection
            .as_ref()
            .filter(|c| !self.one_use && crate::gateway_auth::has_auth(c))
    }
    pub fn refresh_agents(&mut self) {
        if self.phase == Phase::Online
            && self.agent_account().is_some()
            && !self
                .pending
                .values()
                .any(|p| matches!(p.action, Action::Roster))
        {
            // Unscoped by design: the launch profile need not be default.
            self.rpc(
                Action::Roster,
                "profiles.list",
                json!({"include_sessions":true}),
            );
        }
    }
    /// The whole agent list as last read, and when. Asking for an old one starts a single new read
    /// for next time. `None` when this connection cannot read it again.
    pub fn held_agent_list(
        &mut self,
        max_age: std::time::Duration,
    ) -> Option<(std::time::Instant, Value)> {
        if self.phase != Phase::Online || self.agent_account().is_none() {
            return None;
        }
        let reply = self.roster_reply.clone();
        if reply.as_ref().is_none_or(|(at, _)| at.elapsed() >= max_age) {
            self.refresh_agents();
        }
        reply
    }
    pub(super) fn roster(&mut self, v: &Value) {
        let Some(rows) = v["profiles"].as_array() else {
            return;
        };
        self.roster_reply = Some((std::time::Instant::now(), v.clone()));
        let rows = &rows[..rows.len().min(MAX_AGENT_ROSTER)];
        // Monotonic per connection (reset only by `disconnect()` -> `Client::new()`),
        // so an empty `profiles: []` reply cannot re-arm initial adoption later.
        self.drop_saved_agents();
        let had_roster = std::mem::replace(&mut self.roster_seen, true) || !self.agents.is_empty();
        let (mut names, mut roster_rows, mut default_names) = (vec![], vec![], vec![]);
        let mut seen = std::collections::HashSet::new();
        let mut duplicate = std::collections::HashSet::new();
        for row in rows {
            let name = field(row, "name");
            if !valid_profile_name(name) {
                continue;
            }
            if !seen.insert(name) {
                duplicate.insert(name);
            }
            // The authority adds these nullable fields ONLY for an accessible
            // session store, never for metadata-only, linked or parked rows.
            if row.get("canonical_session").is_some()
                && row.get("worker_session").is_some()
                && row.get("last_session").is_some()
            {
                names.push(name.to_owned());
                if row["is_default"] == true {
                    default_names.push(name.to_owned());
                }
                if let Some(agent) = mentions::RosterAgent::from_profile_row(row) {
                    roster_rows.push(agent);
                }
            }
        }
        names.retain(|n| !duplicate.contains(n.as_str()));
        roster_rows.retain(|r| !duplicate.contains(r.name.as_str()));
        let default_agent = default_names
            .into_iter()
            .find(|n| !duplicate.contains(n.as_str()))
            .or_else(|| names.first().cloned());
        mentions::claim_default_handles(&mut roster_rows);
        self.bot_hints = rows
            .iter()
            .filter(|r| !r["canonical_session"].is_null() && valid_profile_name(field(r, "name")))
            .map(|r| field(r, "name").to_owned())
            .collect();
        self.agents = names;
        self.roster_rows = roster_rows;
        self.adopt_bot_metas(v, self.roster_revision);
        let appearances = parse_profile_appearances(v);
        if self.slot == 0 {
            self.profile_appearances = appearances;
        } else {
            self.profile_appearances
                .retain(|k, _| !seen.contains(k.as_str()) || appearances.contains_key(k));
            for (k, a) in appearances {
                if let Some(slot) = self.profile_appearances.get_mut(&k) {
                    *slot = a;
                } else if self.profile_appearances.len() < MAX_AGENT_ROSTER {
                    self.profile_appearances.insert(k, a);
                }
            }
        }
        self.adopt_initial_agent(had_roster, default_agent);
        self.drop_sleepers_without_agent();
        // A no-longer-served owner remains visible; never redirect its draft.
        const MISSING: &str =
            "This agent is unavailable. Choose a served agent to start a new chat.";
        for t in &mut self.tabs {
            if crate::remote_owner::is_remote(&t.profile) {
                continue;
            }
            if !self.agents.contains(&t.profile) && t.error.is_empty() {
                t.error = MISSING.into();
            } else if self.agents.contains(&t.profile) && t.error == MISSING {
                t.error.clear();
            }
        }
    }
    pub(super) fn activate(&mut self, slot: u64) -> bool {
        if slot == self.slot {
            return true;
        }
        let Some(mut parked) = self.parked.remove(&slot) else {
            return false;
        };
        parked.exchange(self);
        self.parked.insert(parked.slot, parked);
        true
    }
    pub(super) fn ensure_agent(&mut self, name: &str) -> Option<u64> {
        if !self.agent_available(name) {
            return None;
        }
        if self.profile() == name {
            return Some(self.slot);
        }
        if let Some(slot) = self.remote_slot(name) {
            return Some(slot);
        }
        if let Some((&slot, _)) = self
            .parked
            .iter()
            .find(|(_, a)| a.connection.as_ref().is_some_and(|c| c.profile == name))
        {
            self.wake_agent(slot);
            return Some(slot);
        }
        let mut account = self.agent_account()?.clone();
        account.profile = name.to_owned();
        let root = if self.slot == 0 {
            &self.tx
        } else {
            &self.parked.get(&0)?.tx
        };
        let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
        self.next_id += 1;
        let slot = self.next_id;
        root.send(Command::Fork { slot, commands }).ok()?;
        let mut other = Client::new(tx);
        other.slot = slot;
        other.connect(account);
        self.parked.insert(slot, Parked::from(other));
        self.adopt_sleepers(name, slot);
        Some(slot)
    }
    pub fn new_agent_tab(&mut self, name: &str) -> bool {
        let Some(slot) = self.ensure_agent(name) else {
            return false;
        };
        self.activate(slot);
        if self.phase == Phase::Lost {
            self.reconnect();
        }
        self.push_draft();
        true
    }
    fn has_valid_tab(&self) -> bool {
        self.selected < self.tabs.len() && self.routing.is_none_or(|i| i < self.tabs.len())
    }
    pub fn open_session_in_new_tab(&mut self, name: &str, id: &str) -> bool {
        if crate::remote_owner::is_remote(name) {
            return self.open_known_remote(name, id);
        }
        if id.is_empty()
            || self.phase != Phase::Online
            || self.routing.is_some_and(|i| i >= self.tabs.len())
        {
            return false;
        }
        let target_slot = if name == self.profile() {
            self.slot
        } else if let Some(slot) = self.ensure_agent(name) {
            slot
        } else {
            return false;
        };
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.slot == target_slot && t.owns_session(id))
        {
            self.select(i);
            if self.phase == Phase::Lost {
                self.reconnect();
            }
            if self.retry || self.archived_parked {
                self.refresh_chat();
            }
            return true;
        }
        self.activate(target_slot);
        if self.phase == Phase::Lost {
            self.reconnect();
        }
        self.push_draft();
        self.open_owned(id);
        true
    }
    pub fn set_tab_unread(&mut self, profile: &str, stored_id: &str, unread: bool) {
        if self.profile() == profile {
            self.session_extras
                .entry(stored_id.into())
                .or_default()
                .unread = unread;
        } else {
            for p in self.parked.values_mut() {
                if p.connection.as_ref().is_some_and(|c| c.profile == profile) {
                    p.session_extras.entry(stored_id.into()).or_default().unread = unread;
                }
            }
        }
        self.sync_tab_unread_owner(profile, stored_id, unread);
    }
    /// Clears every unread mark, also of agents whose chats were not loaded.
    pub fn mark_all_chats_read(&mut self) {
        self.mark_all_tabs_read();
        self.with_unread_owner_mut(|s| {
            let _ = s.mark_all_read(true, &[]);
        });
    }
    pub fn mark_all_tabs_read(&mut self) {
        self.tabs.iter_mut().for_each(|t| t.unread = false);
        self.session_extras
            .values_mut()
            .for_each(|e| e.unread = false);
        for p in self.parked.values_mut() {
            p.session_extras.values_mut().for_each(|e| e.unread = false);
        }
        let mut loaded: Vec<String> = self.tabs.iter().map(|t| t.profile.clone()).collect();
        loaded.push(self.profile().into());
        self.with_unread_owner_mut(|s| {
            let r: Vec<&str> = loaded.iter().map(String::as_str).collect();
            let _ = s.mark_all_read(false, &r);
        });
    }
    pub fn remove_stored_session(&mut self, profile: &str, stored_id: &str) {
        self.reader.cache.remove_for_session(profile, stored_id);
        self.forget_saved_chat(profile, stored_id);
        let roots: Vec<String> = (self.tabs.iter())
            .filter(|t| t.profile == profile && t.owns_session(stored_id))
            .filter_map(|t| t.bot_root.clone().filter(|r| !r.is_empty()))
            .collect();
        if self.profile() == profile {
            self.sessions.retain(|s| s.id != stored_id);
            self.session_extras.remove(stored_id);
            self.retire_closed(profile, &[stored_id.to_owned()]);
        } else {
            let slots: Vec<u64> = self
                .parked
                .iter()
                .filter(|(_, a)| a.connection.as_ref().is_some_and(|c| c.profile == profile))
                .map(|(&s, _)| s)
                .collect();
            let old = self.slot;
            for slot in slots {
                if self.activate(slot) {
                    self.sessions.retain(|s| s.id != stored_id);
                    self.session_extras.remove(stored_id);
                    self.retire_closed(profile, &[stored_id.to_owned()]);
                    self.activate(old);
                }
            }
        }
        let ix: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.profile == profile && t.owns_session(stored_id) && !self.protected(t)
            })
            .map(|(i, _)| i)
            .collect();
        ix.into_iter().rev().for_each(|i| self.close(i));
        self.forget_removed_session_unread(profile, stored_id, &roots);
    }
    pub fn open_agent_session(&mut self, name: &str, id: &str) -> bool {
        self.open_agent_session_mode(name, id, false)
    }
    pub fn open_agent_session_in_place(&mut self, name: &str, id: &str) -> bool {
        self.open_agent_session_mode(name, id, true)
    }
    fn open_agent_session_mode(&mut self, name: &str, id: &str, in_place: bool) -> bool {
        if id.is_empty() || !self.has_valid_tab() {
            return false;
        }
        let Some(slot) = self.ensure_agent(name) else {
            return false;
        };
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| t.slot == slot && t.owns_session(id))
        {
            self.select(i);
            if self.phase == Phase::Lost {
                self.reconnect();
            }
            if self.retry || self.archived_parked {
                self.refresh_chat();
            }
            return true;
        }
        if slot != self.slot || self.phase != Phase::Online {
            let preserve = self.has_draft() || self.protected(self);
            if in_place && !preserve && !self.chat.subscription.is_empty() {
                let sid = self.chat.id.clone();
                let sub = self.chat.subscription.clone();
                self.rpc(
                    Action::Detach,
                    "session.detach",
                    json!({"session_id": sid, "subscription_id": sub}),
                );
            }
            self.activate(slot);
            if self.phase == Phase::Lost {
                self.reconnect();
            }
            if in_place && !preserve {
                self.save_tab_transcript_at(self.selected);
                self.last_view += 1;
                let mut t = Tab::new(self.last_view);
                t.slot = self.slot;
                t.profile = self.profile().into();
                if let Some(cur) = self.tabs.get_mut(self.selected) {
                    *cur = t;
                }
            } else {
                self.push_draft();
            }
        }
        self.open_owned_mode(id, in_place);
        true
    }
    pub(super) fn pending_for(&self, slot: u64) -> &HashMap<u64, Pending> {
        static EMPTY: std::sync::OnceLock<HashMap<u64, Pending>> = std::sync::OnceLock::new();
        if slot == self.slot {
            &self.pending
        } else {
            self.parked
                .get(&slot)
                .map_or_else(|| EMPTY.get_or_init(HashMap::new), |a| &a.pending)
        }
    }
    pub fn phase_for(&self, t: &Tab) -> Phase {
        self.parked.get(&t.slot).map_or(self.phase, |a| a.phase)
    }
    pub fn approval_revision_for(&self, t: &Tab) -> Option<u64> {
        let active = (t.slot == self.slot).then_some(self.approval_revision);
        active.or_else(|| self.parked.get(&t.slot).map(|p| p.approval_revision))
    }
    pub fn default_for(&self, t: &Tab) -> &Model {
        self.new_chat_model(t).unwrap_or_else(|| {
            self.parked
                .get(&t.slot)
                .map_or(&self.default_model, |a| &a.default_model)
        })
    }
    pub fn mail_for(&self, t: &Tab) -> &mail::Mail {
        self.parked.get(&t.slot).map_or(&self.mail, |a| &a.mail)
    }
    pub fn retry_timer(&self) -> Option<(u64, std::time::Duration)> {
        self.recovery
            .timer
            .into_iter()
            .chain(self.parked.values().filter_map(|p| p.recovery.timer))
            .min_by_key(|&(id, delay)| (delay, id))
    }
    pub fn event(&mut self, e: Event) {
        if !self.has_valid_tab() {
            return;
        }
        let (slot, mut event) = match e {
            Event::Agent { slot, event } => (slot, *event),
            other => (0, other),
        };
        let old = self.slot;
        if !self.activate(slot) {
            return;
        }
        self.own_remote_event(&mut event);
        // Non-tab replies (e.g. an unavailable model list) may set a warning.
        // Never attach that warning to the selected editor of another agent.
        let previous = self.routing;
        if self.tabs.get(self.selected).is_some_and(|t| t.slot != slot) {
            self.routing = self.tabs.iter().position(|t| t.slot == slot);
        }
        self.note_screen_start(&event);
        self.reduce(event);
        self.recheck_lost_steers();
        self.routing = previous.filter(|&i| i < self.tabs.len());
        self.sweep_missing_restored();
        self.activate(old);
    }
    // Adopt once per connection lifetime on an untouched initial `"default"` tab.
    // Bail if interactive state was set (`search`, `query`, `draft_directory`,
    // `chat.model`, `chat.effort`, `chat.effort_wire`, or non-`Sessions`
    // `workspace_mode`), and clear cached server/profile state on adoption.
    fn adopt_initial_agent(&mut self, had_roster: bool, target: Option<String>) {
        let ready = !had_roster && self.slot == 0 && self.phase == Phase::Online && !self.one_use;
        let on_default = self.connection.is_some()
            && self.profile() == "default"
            && !self.agent_available("default");
        let solo = self.parked.is_empty() && self.tabs.len() == 1 && self.closed.is_empty();
        let filtered = !self.search.is_empty() || !self.query.is_empty();
        if !(ready && on_default && solo) || filtered {
            return;
        }
        let Some(target) = target.filter(|t| t != "default" && self.agent_available(t)) else {
            return;
        };
        let t = &self.tabs[0];
        let empty = [&t.chat.id, &t.chat.stored, &t.chat.title, &t.lookup]
            .into_iter()
            .all(String::is_empty);
        let customized = t.draft_directory.is_some()
            || t.chat.model != Model::default()
            || t.chat.effort.is_some()
            || t.chat.effort_wire.is_some()
            || t.workspace_mode != WorkspaceMode::Sessions;
        if t.slot != 0 || t.profile != "default" || !empty || !t.chat.rows.is_empty() || customized
        {
            return;
        }
        if t.bot_root.is_some() || t.has_draft() || self.protected(t) {
            return;
        }
        if let Some(conn) = self.connection.as_mut() {
            conn.profile.clone_from(&target);
        }
        let tab = &mut self.tabs[0];
        (tab.profile, tab.draft_key) = (target, String::new());
        tab.error.clear();
        (tab.chat.effort_caps, tab.chat.metrics) = (None, Default::default());
        (self.sessions, self.session_extras, self.cursor) = Default::default();
        (self.models, self.model_catalog, self.default_model) = Default::default();
        self.set_new_chat_model(None);
        (self.effort_catalog, self.default_effort, self.daybreak) =
            (Default::default(), "medium", false);
        (self.next_directory, self.storage_corrupt, self.replace_list) = (None, None, false);
        (self.list_settled, self.list_failed, self.list_requested) = (false, false, true);
        (self.refresh_pending, self.approval_mode) = (false, None);
        self.approval_revision += 1;
        self.reset_and_redial();
    }
    fn reset_and_redial(&mut self) {
        self.one_use = false;
        self.forget_connection_history();
        self.recovery.reset_backoff();
        self.recovery.reason.clear();
        (self.recovery.retryable, self.recovery.timer, self.phase) = (false, None, Phase::Lost);
        self.dial();
    }
    /// Redial a single moved profile's socket in place (Desktop `redial-moved-profile.ts`)
    /// without blanking the page or disturbing other active/parked profiles.
    pub fn redial_moved_profile(
        &mut self,
        profile: &str,
        url: String,
        token: String,
        oauth: bool,
    ) -> bool {
        let apply = |c: &mut Self| {
            if let Some(conn) = c.connection.as_mut() {
                (conn.url, conn.token, conn.oauth) = (url, token, oauth);
            }
            // One that rests uses the new address when it is needed.
            if !c.agent_rests(c.slot) {
                c.reset_and_redial();
            }
        };
        if self.profile() == profile && self.connection.is_some() {
            apply(self);
            return true;
        }
        let slot = self.parked.iter().find_map(|(&s, a)| {
            a.connection
                .as_ref()
                .is_some_and(|c| c.profile == profile)
                .then_some(s)
        });
        let old = self.slot;
        if slot.filter(|&s| self.activate(s)).is_none() {
            return false;
        }
        apply(self);
        self.activate(old);
        true
    }
}

#[cfg(test)]
mod moved_profile_tests {
    use super::*;
    macro_rules! b { ($($t:tt)*) => { $($t)* }; }
    #[test]
    fn redial_moved_profile_retargets_only_the_moved_parked_or_active_socket() {
        b! {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (mut client, mut cn, host) = (Client::new(tx), Connection::default(), |k| format!("https://host-{k}.example.test"));
            (cn.url, cn.token, cn.profile) = (host("a"), "tok-a".into(), "default".into()); client.connect(cn); let _ = rx.try_recv();
            client.set_agents_for_test(vec!["default".into(), "beta".into()]);
            let beta_slot = client.ensure_agent("beta").expect("forked beta slot");
            let chk = |q: &mut tokio::sync::mpsc::UnboundedReceiver<Command>, p, k, t, o| { let Ok(Command::Connect(c)) = q.try_recv() else { panic!("expected Connect") }; assert_eq!((&*c.profile, c.url, &*c.token, c.oauth), (p, host(k), t, o)); };
            let Ok(Command::Fork { slot, commands: mut beta_rx }) = rx.try_recv() else { panic!("expected Fork") };
            assert_eq!(slot, beta_slot); chk(&mut beta_rx, "beta", "a", "tok-a", false);
            assert!(client.redial_moved_profile("beta", host("b"), "tok-b".into(), true) && rx.try_recv().is_err() && client.connection.as_ref().unwrap().url == host("a"));
            chk(&mut beta_rx, "beta", "b", "tok-b", true);
            assert!(client.redial_moved_profile("default", host("c"), "tok-c".into(), false) && beta_rx.try_recv().is_err());
            chk(&mut rx, "default", "c", "tok-c", false); assert!(!client.redial_moved_profile("missing", host("d"), "tok-d".into(), false));
        }
    }
    #[test]
    fn pending_for_unknown_slot_returns_empty() {
        b! {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel(); let mut c = Client::new(tx);
            c.phase = Phase::Online; c.tools_test_owner(0, "default"); c.connection.as_mut().unwrap().token = "tok".into();
            let (view, mk) = (c.view_id, |owner, action| Pending { owner, action });
            c.pending.insert(10, mk(Some(view), Action::Branch(0))); c.set_agents_for_test(vec!["default".into(), "beta".into()]);
            let beta = c.ensure_agent("beta").unwrap(); c.parked.get_mut(&beta).unwrap().pending.insert(20, mk(None, Action::Models));
            assert!(c.pending_for(0).contains_key(&10) && !c.pending_for(0).contains_key(&20) && c.pending_for(beta).contains_key(&20) && !c.pending_for(beta).contains_key(&10));
            let mut ghost = Tab::new(view); ghost.slot = 999;
            assert!(c.pending_for(999).is_empty() && c.protected(&c.tabs[0]) && !c.protected(&ghost));
            c.activate(beta); assert!(c.pending_for(999).is_empty() && c.pending_for(0).contains_key(&10));
        }
    }
    #[test]
    fn event_and_open_agent_session_guard_empty_tabs_and_oob_cursors() {
        b! {
            for (clear, selected, routing) in [(false, 99, None), (false, 0, Some(42)), (false, 99, Some(42)), (true, 0, None), (true, 99, Some(42))] {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel(); let mut c = Client::new(tx); c.phase = Phase::Online;
                c.tools_test_owner(0, "default"); c.connection.as_mut().unwrap().token = "tok".into(); c.set_agents_for_test(vec!["default".into(), "beta".into()]);
                if clear { c.tabs.clear(); } (c.selected, c.routing) = (selected, routing);
                c.event(Event::Disconnected("drop".into())); c.event(Event::Connecting(String::new()));
                assert!(c.phase == Phase::Online && !c.open_agent_session("default", "s1") && !c.open_agent_session_in_place("beta", "s1") && (routing.is_none() || !c.open_session_in_new_tab("default", "s1")) && rx.try_recv().is_err());
            }
        }
    }
    b! { #[test] fn profile_name_and_bot_hints_reject_invalid() {
    for bad in ["", " ", " a", "a ", ".", "..", "a/b", "a\\b", "a\nb", "a\0b"] { assert!(!valid_profile_name(bad)); }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel(); let mut c = Client::new(tx); let rows: Vec<Value> = [".", "..", "a/b", "a\\b", "a\0b", "ok"].into_iter().map(|n| json!({"name": n, "canonical_session": "s", "worker_session": null, "last_session": null, "color": "blue"})).collect(); c.roster(&json!({"profiles": rows}));
    assert!(valid_profile_name("a.b") && c.agent_profiles() == ["ok"] && c.bot_hints == ["ok"] && c.profile_appearances().len() == 1); } }
}

#[path = "agents_query.rs"]
mod query;

#[cfg(test)]
#[path = "agents_adopt_tests.rs"]
mod adopt_tests;
