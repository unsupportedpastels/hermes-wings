use super::{LiveState, active_project};
use crate::upstream::SharedHttpProxy;
use crate::workspace::ConnectionMode;
use wings_protocol::core::Phase;
use wings_protocol::local_attach;
use wings_protocol::sidebar_model::PortalProject;

impl LiveState {
    pub fn new(http_client: SharedHttpProxy) -> Self {
        Self {
            http_client,
            ..Self::default()
        }
    }
    /// Maps `core::Client::phase` strictly to [`ConnectionMode`].
    pub const fn mode_from_phase(phase: Phase) -> ConnectionMode {
        match phase {
            Phase::Setup | Phase::Lost => ConnectionMode::Disconnected,
            Phase::Connecting => ConnectionMode::Connecting,
            Phase::Online => ConnectionMode::Connected,
        }
    }
    /// Clears transient caches after disconnecting or switching to fixture mode.
    pub fn reset_for_offline(&mut self) {
        self.local_setup.cancel();
        self.login.cancel();
        self.media_thumbs.clear();
        *self = Self {
            http_client: self.http_client.clone(),
            pump_started: self.pump_started,
            status_pump_started: self.status_pump_started,
            connection_generation: self.connection_generation.wrapping_add(1),
            saved_connection: self.saved_connection.take(),
            composer_autopredict_disabled: self.composer_autopredict_disabled,
            subagent_polls: self.subagent_polls.for_offline(),
            presence: self.presence.for_offline(),
            prompt_history: self.prompt_history.for_offline(),
            host_labels: std::mem::take(&mut self.host_labels),
            ..Self::default()
        };
    }
    pub(crate) fn need_appearances(&self) -> bool {
        !self.fetched_appearances && !self.appearances_in_flight
    }
    pub(crate) fn finish_appearances(&mut self, gen_id: u64, started: bool) {
        self.appearances_in_flight &= !(started && self.connection_generation == gen_id);
    }
    pub(crate) fn set_cached_projects(&mut self, prof: String, ps: Vec<PortalProject>) {
        let keep = |k: &(String, String)| k.0 != prof || active_project(&ps, &k.1);
        self.cached_project_sessions.retain(|k, _| keep(k));
        self.fetched_project_sessions.retain(keep);
        self.project_session_req.retain(|k, _| keep(k));
        self.cached_projects.insert(prof, ps);
    }
    /// Whether the chats of project `id` were read since this window connected.
    pub(crate) fn has_read_project(&self, profile: &str, id: &str) -> bool {
        let key = (
            crate::workspace_mutations::norm_profile(profile).to_owned(),
            id.to_owned(),
        );
        self.cached_project_sessions.contains_key(&key)
    }
    pub(super) fn can_cache_project(&self, k: &(String, String), req: u64) -> bool {
        let has = |ps: &Vec<PortalProject>| active_project(ps, &k.1);
        self.project_session_req.get(k) == Some(&req)
            && self.fetched_project_sessions.contains(k)
            && self.cached_projects.get(&k.0).is_some_and(has)
    }
    pub(crate) fn take_local_attach<R>(
        &mut self,
        addr: &str,
        tok: String,
        rt: Option<R>,
    ) -> Result<(local_attach::Attempt, R), Option<&'static str>> {
        self.local_setup.cancel();
        let attempt = self.local_setup.connect(addr, tok).ok_or(None)?;
        if let Some(rt) = rt {
            return Ok((attempt, rt));
        }
        self.local_setup.cancel();
        self.connect_busy = false;
        Err(Some("Background runtime unavailable for local attach."))
    }
}
