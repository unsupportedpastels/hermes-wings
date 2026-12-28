//! Per-window state cache and OpenRPC response payload structs for `project_rpcs_ext`.

use std::collections::HashMap;

use serde_json::Value;
use wings_protocol::core::Phase;
use wings_protocol::sidebar_model::PortalProject;

use crate::live_rest::parse_projects_response;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// A new chat waiting for its stored id, to be filed into the project it was started from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingChat {
    pub(crate) view_id: u64,
    pub(crate) profile: String,
    pub(crate) project_id: String,
}

/// Per-window cache for extension `projects.*` state, fenced by `(generation, target_url)`.
#[derive(Default)]
pub(crate) struct ProjectRpcState {
    generation: u64,
    target_url: Option<String>,
    listed_projects: HashMap<String, Vec<PortalProject>>,
    active_projects: HashMap<String, Option<String>>,
    list_fetch_seq: HashMap<String, u64>,
    next_rev: u64,
    floor_rev: u64,
    profile_rev: HashMap<String, u64>,
    unsupported_methods: HashMap<(u64, &'static str), u128>,
    pub(crate) pending_chats: Vec<PendingChat>,
    /// Connection whose "can a model answer" is known or being asked.
    pub(crate) inference_of: Option<u64>,
    /// This machine's names while a chat of another one is in front.
    pub(crate) home_names: Option<crate::remote_tabs::HomeNames>,
    /// Folded machines, which the roster read leaves out.
    pub(crate) folded_machines: Vec<crate::upstream::connection_store::SavedConnection>,
}

impl ProjectRpcState {
    pub(super) fn matches_target(&self, generation: u64, target_url: Option<&str>) -> bool {
        self.generation == generation && self.target_url.as_deref() == target_url
    }

    fn reset_revs(&mut self) {
        self.next_rev = self.next_rev.wrapping_add(1);
        self.floor_rev = self.next_rev;
        self.profile_rev.clear();
    }

    pub(crate) fn sync_target(&mut self, generation: u64, target_url: Option<&str>) {
        if !self.matches_target(generation, target_url) {
            self.generation = generation;
            self.target_url = target_url.map(str::to_owned);
            self.listed_projects.clear();
            self.active_projects.clear();
            self.list_fetch_seq.clear();
            self.unsupported_methods.clear();
            self.pending_chats.clear();
            self.reset_revs();
        }
    }

    /// Clears cached unsupported flags on disconnect (so upgraded backends are re-probed),
    /// and clears cached project listings / active IDs when returning to `Phase::Setup`.
    pub(crate) fn on_disconnect(&mut self, phase: Phase) {
        self.unsupported_methods.clear();
        if phase == Phase::Setup {
            self.listed_projects.clear();
            self.active_projects.clear();
            self.list_fetch_seq.clear();
            self.reset_revs();
        }
    }

    pub(super) fn prune_slot_epoch(&mut self, slot: u64, epoch: u128) {
        self.unsupported_methods
            .retain(|&(s, _), e| s != slot || *e == epoch);
    }

    pub(crate) fn mark_unsupported(&mut self, slot: u64, epoch: u128, method: &'static str) {
        self.prune_slot_epoch(slot, epoch);
        self.unsupported_methods.insert((slot, method), epoch);
    }

    pub(super) fn is_unsupported(&self, slot: u64, epoch: u128, method: &str) -> bool {
        self.unsupported_methods.get(&(slot, method)) == Some(&epoch)
    }

    // A sibling can initialize its target for a different agent while a shared
    // tree is in flight. Only an edit for this profile supersedes its selection.
    pub(crate) fn profile_edit_rev(&self, profile: &str) -> Option<u64> {
        self.profile_rev.get(norm_profile(profile)).copied()
    }

    pub(super) fn profile_rev(&self, profile: &str) -> u64 {
        self.profile_edit_rev(profile).unwrap_or(self.floor_rev)
    }

    pub(super) fn is_current_rev(&self, profile: &str, rev: u64) -> bool {
        self.profile_rev(profile) == rev
    }

    pub(super) fn bump_rev(&mut self, profile: &str) {
        self.next_rev = self.next_rev.wrapping_add(1);
        self.profile_rev
            .insert(norm_profile(profile).to_owned(), self.next_rev);
    }

    pub(super) fn next_list_seq(&mut self, profile: &str) -> u64 {
        let entry = self
            .list_fetch_seq
            .entry(norm_profile(profile).to_owned())
            .or_default();
        *entry = entry.wrapping_add(1);
        *entry
    }

    pub(super) fn is_current_list_seq(&self, profile: &str, seq: u64) -> bool {
        self.list_fetch_seq.get(norm_profile(profile)) == Some(&seq)
    }

    pub(super) fn active_for(&self, profile: &str) -> Option<&str> {
        self.active_projects
            .get(norm_profile(profile))
            .and_then(Option::as_deref)
    }

    /// Active project of every agent that has one.
    pub(crate) fn active_map(&self) -> HashMap<String, String> {
        self.active_projects
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
            .collect()
    }

    pub(super) fn listed_for(&self, profile: &str) -> Option<&[PortalProject]> {
        self.listed_projects
            .get(norm_profile(profile))
            .map(Vec::as_slice)
    }

    pub(super) fn record_active_id(&mut self, profile: &str, active_id: Option<String>) {
        self.active_projects
            .insert(norm_profile(profile).to_owned(), active_id);
        self.bump_rev(profile);
    }

    pub(crate) fn record_active_from(&mut self, profile: &str, value: &Value) {
        if value.get("active_id").is_some()
            && let Ok(active_id) = PortalProject::parse_active_id(value)
        {
            self.active_projects
                .insert(norm_profile(profile).to_owned(), active_id);
        }
    }

    pub(crate) fn invalidate_listed(&mut self, profile: &str) {
        self.listed_projects.remove(norm_profile(profile));
        self.bump_rev(profile);
    }

    pub(super) fn record_listed(
        &mut self,
        profile: &str,
        projects: Vec<PortalProject>,
        active_id: Option<String>,
    ) {
        let key = norm_profile(profile).to_owned();
        self.listed_projects.insert(key.clone(), projects);
        self.active_projects.insert(key, active_id);
        self.bump_rev(profile);
    }

    pub(super) fn upsert_listed(&mut self, profile: &str, project: &PortalProject) {
        let Some(list) = self.listed_projects.get_mut(norm_profile(profile)) else {
            return;
        };
        if let Some(existing) = list.iter_mut().find(|p| p.id == project.id) {
            *existing = project.clone();
        } else {
            list.push(project.clone());
        }
    }
}

fn merge_project_metadata(dst: &mut PortalProject, src: &PortalProject) {
    if !src.slug.trim().is_empty() {
        dst.slug.clone_from(&src.slug);
    }
    if !src.name.trim().is_empty() {
        dst.name.clone_from(&src.name);
    }
    dst.primary_path.clone_from(&src.primary_path);
    dst.icon.clone_from(&src.icon);
    dst.color.clone_from(&src.color);
    if src.folders.is_some() {
        dst.folders.clone_from(&src.folders);
    }
    if src.agents.is_some() {
        dst.agents.clone_from(&src.agents);
    }
    dst.archived = src.archived;
}

pub(crate) fn patch_cached_project(
    ws: &mut WingsWorkspace,
    profile: &str,
    project: &PortalProject,
) -> bool {
    let want = norm_profile(profile);
    let mut changed = false;
    for (prof, list) in &mut ws.live.cached_projects {
        if norm_profile(prof) != want {
            continue;
        }
        if let Some(existing) = list.iter_mut().find(|p| p.id == project.id) {
            merge_project_metadata(existing, project);
            changed = true;
        }
    }
    changed
}

pub(super) fn parse_list_payload(
    value: &Value,
    profile: &str,
) -> Result<(Vec<PortalProject>, Option<String>), &'static str> {
    if !value
        .as_object()
        .is_some_and(|obj| obj.get("projects").is_some_and(Value::is_array))
    {
        return Err("Unexpected projects payload.");
    }
    let active_id = PortalProject::parse_active_id(value)?;
    Ok((parse_projects_response(value, profile), active_id))
}
