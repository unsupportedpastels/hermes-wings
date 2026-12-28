//! JSON-RPC 2.0 wire contracts, validation, and slot-pinned dispatch for the 10
//! additional `projects.*` methods (`list`, `get`, `add_folder`, `remove_folder`,
//! `set_primary`, `archive`, `set_active`, `for_cwd`, `discover_repos`,
//! `record_repos`) matching `6ecdb1f` (`tui_gateway/contracts/projects_pets.py`).

use super::{NO_PROJECT_ID, PortalProject, trimmed_opt};
use crate::core::workspace_move::clean_workspace_cwd;
use crate::core::{Client, Phase};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
#[path = "projects_rpc_tests.rs"]
mod tests;

type Reply = async_channel::Receiver<Result<Value, String>>;

const MAX_PROJECT_ID_BYTES: usize = 128;
const MAX_LABEL_CHARS: usize = 120;
const OFFLINE_ERR: &str = "Offline. Reconnect to the gateway and try again.";
const UNCONNECTED_PROFILE_ERR: &str = "Target profile is not connected on this socket.";

impl PortalProject {
    /// JSON-RPC method: list all stored projects (including archived) and `active_id`.
    pub const METHOD_LIST: &str = "projects.list";
    /// JSON-RPC method: fetch one stored project with its folders.
    pub const METHOD_GET: &str = "projects.get";
    /// JSON-RPC method: attach a folder (optionally as primary) to a project.
    pub const METHOD_ADD_FOLDER: &str = "projects.add_folder";
    /// JSON-RPC method: detach a folder from a project.
    pub const METHOD_REMOVE_FOLDER: &str = "projects.remove_folder";
    /// JSON-RPC method: mark an attached folder as the project's primary path.
    pub const METHOD_SET_PRIMARY: &str = "projects.set_primary";
    /// JSON-RPC method: archive or restore a project; returns `ProjectsPayload`.
    pub const METHOD_ARCHIVE: &str = "projects.archive";
    /// JSON-RPC method: set or clear the active project for a profile.
    pub const METHOD_SET_ACTIVE: &str = "projects.set_active";
    /// JSON-RPC method: resolve the owning project, cwd, and git branch for a path.
    pub const METHOD_FOR_CWD: &str = "projects.for_cwd";
    /// JSON-RPC method: return cached/session-derived git repos (or scan on host).
    pub const METHOD_DISCOVER_REPOS: &str = "projects.discover_repos";
    /// JSON-RPC method: persist desktop-scanned repo roots and return the merged list.
    pub const METHOD_RECORD_REPOS: &str = "projects.record_repos";

    /// All 10 extension `projects.*` JSON-RPC method names (`M-11`).
    pub const ALL_EXT_METHODS: [&str; 10] = [
        Self::METHOD_LIST,
        Self::METHOD_GET,
        Self::METHOD_ADD_FOLDER,
        Self::METHOD_REMOVE_FOLDER,
        Self::METHOD_SET_PRIMARY,
        Self::METHOD_ARCHIVE,
        Self::METHOD_SET_ACTIVE,
        Self::METHOD_FOR_CWD,
        Self::METHOD_DISCOVER_REPOS,
        Self::METHOD_RECORD_REPOS,
    ];

    /// Returns `true` when `error` reports JSON-RPC `-32601` / missing method on an
    /// older gateway.
    pub fn is_rpc_method_not_found(error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        lower.contains("-32601")
            || lower.contains("method not found")
            || lower.contains("method-not-found")
            || lower.contains("method_not_found")
            || lower.contains("unknown method")
            || lower.contains("no such method")
            || lower.contains("unsupported method")
            || lower.contains("method not supported")
    }

    /// Extracts an optional `active_id` string field from a `projects.*` reply object.
    /// Returns `Err` when the key is present with a non-string, non-null value.
    pub fn parse_active_id(value: &Value) -> Result<Option<String>, &'static str> {
        let Some(raw) = value.get("active_id") else {
            return Ok(None);
        };
        if raw.is_null() {
            return Ok(None);
        }
        raw.as_str()
            .map(|s| trimmed_opt(Some(s)).map(str::to_owned))
            .ok_or("Unexpected active_id field in projects reply.")
    }

    /// Parses a `ProjectResult` (`{ "project": { ... } }`) envelope into a
    /// [`PortalProject`], stamping `default_profile` and fallback `slug` when absent.
    pub fn parse_single_result(value: &Value, default_profile: &str) -> Result<Self, &'static str> {
        let Some(item) = value.get("project").filter(|v| v.is_object()) else {
            return Err("Unexpected project reply.");
        };
        let mut proj = serde_json::from_value::<Self>(item.clone())
            .map_err(|_| "Unexpected project reply.")?;
        if proj.id.trim().is_empty() {
            return Err("Project reply is missing an id.");
        }
        if proj.profile.is_none() && !default_profile.trim().is_empty() {
            proj.profile = Some(default_profile.trim().to_owned());
        }
        if proj.slug.trim().is_empty() {
            proj.slug = proj.id.clone();
        }
        Ok(proj)
    }

    /// Validates a `projects.for_cwd` (`ProjectsForCwdResult`) reply envelope.
    pub fn validate_for_cwd_reply(value: &Value) -> Result<(), &'static str> {
        let parsed: ProjectForCwdPayload = serde_json::from_value(value.clone())
            .map_err(|_| "Unexpected projects.for_cwd reply.")?;
        let _ = (&parsed.project, &parsed.cwd, &parsed.branch);
        Ok(())
    }

    /// Validates a `projects.discover_repos` (`ProjectsDiscoverReposResult`) reply envelope.
    pub fn validate_discover_repos_reply(value: &Value) -> Result<(), &'static str> {
        let parsed: DiscoverReposPayload = serde_json::from_value(value.clone())
            .map_err(|_| "Unexpected projects.discover_repos reply.")?;
        let _ = (&parsed.repos, &parsed.discovery_policy);
        Ok(())
    }

    /// Validates a `projects.record_repos` (`ProjectsRecordReposResult`) reply envelope.
    pub fn validate_record_repos_reply(value: &Value) -> Result<(), &'static str> {
        let parsed: RecordReposPayload = serde_json::from_value(value.clone())
            .map_err(|_| "Unexpected projects.record_repos reply.")?;
        let _ = (&parsed.repos, &parsed.discovery_policy, parsed.accepted);
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct DiscoveredRepo {
    root: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    sessions: u64,
    #[serde(default)]
    last_active: f64,
}

#[derive(Deserialize, Serialize)]
struct RepoDiscoveryPolicy {
    enabled: bool,
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    exclude_paths: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct DiscoverReposPayload {
    repos: Vec<DiscoveredRepo>,
    #[serde(default)]
    discovery_policy: Option<RepoDiscoveryPolicy>,
}

#[derive(Deserialize, Serialize)]
struct RecordReposPayload {
    repos: Vec<DiscoveredRepo>,
    #[serde(default)]
    discovery_policy: Option<RepoDiscoveryPolicy>,
    accepted: bool,
}

#[derive(Deserialize, Serialize)]
struct ProjectForCwdPayload {
    #[serde(default)]
    project: Option<PortalProject>,
    cwd: String,
    #[serde(default)]
    branch: String,
}

#[derive(Serialize)]
struct ProfileParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
}

#[derive(Serialize)]
struct ProjectIdParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    id: String,
}

#[derive(Serialize)]
struct ProjectsAddFolderParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    id: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    is_primary: bool,
}

#[derive(Serialize)]
struct ProjectFolderParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    id: String,
    path: String,
}

#[derive(Serialize)]
struct ProjectsArchiveParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    id: String,
    restore: bool,
}

#[derive(Serialize)]
struct ProjectsSetActiveParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Serialize)]
struct ProjectsForCwdParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
}

#[derive(Serialize)]
struct ProjectsDiscoverReposParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    scan: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordRepoItem {
    root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum RecordRepoEntry {
    Path(String),
    Item(RecordRepoItem),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoDiscoveryPolicyParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_scan_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_scan_roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_scan_exclude_paths: Option<Vec<String>>,
}

#[derive(Serialize)]
struct ProjectsRecordReposParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repos: Option<Vec<RecordRepoEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    discovery_policy: Option<RepoDiscoveryPolicyParams>,
}

fn immediate_err(msg: &'static str) -> Reply {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(Err(msg.into()));
    rx
}

fn clean_profile(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Profile name must not contain control characters.");
    }
    Ok(Some(trimmed.to_owned()))
}

fn clean_project_id(raw: &str) -> Result<String, &'static str> {
    let valid = !raw.is_empty()
        && raw.len() <= MAX_PROJECT_ID_BYTES
        && raw != "."
        && !raw.contains("..")
        && raw != NO_PROJECT_ID
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if valid {
        Ok(raw.to_owned())
    } else {
        Err("Project id is invalid.")
    }
}

fn clean_folder_path(raw: &str) -> Result<String, &'static str> {
    clean_workspace_cwd(raw)
        .map(str::to_owned)
        .ok_or("Folder path must be an absolute or home-rooted path.")
}

fn clean_label(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Label must not contain control characters.");
    }
    if trimmed.chars().count() > MAX_LABEL_CHARS {
        return Err("Label is too long.");
    }
    Ok(Some(trimmed.to_owned()))
}

fn clean_repo_entries(raw: Option<&[Value]>) -> Result<Option<Vec<RecordRepoEntry>>, &'static str> {
    let Some(items) = raw else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let entry: RecordRepoEntry = serde_json::from_value(item.clone())
            .map_err(|_| "Each repo entry must be a path string or {root, label} object.")?;
        match entry {
            RecordRepoEntry::Path(path) => {
                if path.trim().is_empty() {
                    continue;
                }
                out.push(RecordRepoEntry::Path(clean_folder_path(&path)?));
            }
            RecordRepoEntry::Item(rec) => {
                if rec.root.trim().is_empty() {
                    continue;
                }
                out.push(RecordRepoEntry::Item(RecordRepoItem {
                    root: clean_folder_path(&rec.root)?,
                    label: clean_label(rec.label.as_deref())?,
                }));
            }
        }
    }
    Ok(Some(out))
}

fn clean_policy_paths(list: Option<Vec<String>>) -> Result<Option<Vec<String>>, &'static str> {
    let Some(items) = list else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().any(char::is_control) || trimmed.len() > 4096 {
            return Err("Discovery policy path is invalid.");
        }
        out.push(trimmed.to_owned());
    }
    Ok(Some(out))
}

fn clean_discovery_policy(
    raw: Option<&Value>,
) -> Result<Option<RepoDiscoveryPolicyParams>, &'static str> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let mut policy: RepoDiscoveryPolicyParams = serde_json::from_value(val.clone())
        .map_err(|_| "Discovery policy contains invalid or unknown fields.")?;
    policy.roots = clean_policy_paths(policy.roots)?;
    policy.exclude_paths = clean_policy_paths(policy.exclude_paths)?;
    policy.repo_scan_roots = clean_policy_paths(policy.repo_scan_roots)?;
    policy.repo_scan_exclude_paths = clean_policy_paths(policy.repo_scan_exclude_paths)?;
    Ok(Some(policy))
}

fn serialize_params<T: Serialize>(payload: &T) -> Result<Value, &'static str> {
    let val = serde_json::to_value(payload).map_err(|_| "Failed to serialize project params.")?;
    if val.is_object() {
        Ok(val)
    } else {
        Ok(json!({}))
    }
}

impl Client {
    /// Returns the open agent slot serving `profile`, or `None` when an explicit
    /// `profile` has no open slot (never falling back to slot 0 for another profile).
    pub fn project_target_slot(&self, profile: Option<&str>) -> Option<u64> {
        let Some(prof) = trimmed_opt(profile) else {
            return Some(self.agent_slot());
        };
        self.workspace_slot(prof)
    }

    /// Returns `(slot, epoch)` for the slot serving `profile` without altering the
    /// active slot, selected tab, or unread state. Returns `None` when `profile`
    /// has no open slot or is parked without an open tab to inspect.
    pub fn project_slot_epoch(&mut self, profile: Option<&str>) -> Option<(u64, u128)> {
        let slot = self.project_target_slot(profile)?;
        if slot == self.agent_slot() {
            return Some((slot, self.sidebar_epoch.as_u128()));
        }
        fn norm(s: &str) -> &str {
            trimmed_opt(Some(s)).unwrap_or("default")
        }
        let want = norm(profile?);
        let prev = self.selected;
        let cur_prof = norm(self.profile());
        if self.tabs.get(prev).map(|t| norm(&t.profile)) != Some(cur_prof) {
            return None;
        }
        let idx = self.tabs.iter().position(|t| norm(&t.profile) == want)?;
        if !self.select_silent(idx) {
            return None;
        }
        let out = (self.agent_slot() == slot).then(|| (slot, self.sidebar_epoch.as_u128()));
        let _ = self.select_silent(prev);
        out
    }

    /// Returns `true` when the slot owning `profile` (or the active slot when
    /// `profile` is `None`/blank) is currently online without switching sockets.
    pub fn project_target_online(&self, profile: Option<&str>) -> bool {
        let Some(prof) = trimmed_opt(profile) else {
            return self.phase == Phase::Online;
        };
        self.workspace_slot(prof)
            .is_some_and(|slot| self.workspace_slot_online(slot, prof))
    }

    /// Sends a `projects.*` JSON-RPC call on the slot owning `profile` without
    /// changing `self.agent_slot()`, changing `self.selected`, or silently
    /// switching to another profile's socket when the owning slot is offline.
    pub fn project_rpc(
        &mut self,
        profile: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> Reply {
        if !method.starts_with("projects.") {
            return immediate_err("Expected a projects.* JSON-RPC method.");
        }
        if !params.is_object() {
            return immediate_err("Project RPC params must be a JSON object.");
        }
        let prof = match clean_profile(profile) {
            Ok(p) => p,
            Err(msg) => return immediate_err(msg),
        };
        let Some(prof) = prof else {
            return self.agent_rpc(None, method, params);
        };
        let Some(slot) = self.workspace_slot(&prof) else {
            return immediate_err(UNCONNECTED_PROFILE_ERR);
        };
        self.workspace_slot_rpc(slot, &prof, method, params)
            .unwrap_or_else(|| immediate_err(OFFLINE_ERR))
    }

    fn send_typed<T: Serialize>(
        &mut self,
        profile: Option<&str>,
        method: &'static str,
        payload: &T,
    ) -> Reply {
        match serialize_params(payload) {
            Ok(params) => self.project_rpc(profile, method, params),
            Err(msg) => immediate_err(msg),
        }
    }

    /// Calls `projects.list` (`ProfileParams` -> `ProjectsPayload`).
    pub fn projects_list(&mut self, profile: Option<&str>) -> Reply {
        let prof = match clean_profile(profile) {
            Ok(p) => p,
            Err(msg) => return immediate_err(msg),
        };
        let payload = ProfileParams {
            profile: prof.clone(),
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_LIST, &payload)
    }

    /// Calls `projects.get` (`ProjectIdParams` -> `ProjectResult`).
    pub fn projects_get(&mut self, profile: Option<&str>, id: &str) -> Reply {
        let (prof, id) = match (clean_profile(profile), clean_project_id(id)) {
            (Ok(p), Ok(id)) => (p, id),
            (Err(m), _) | (_, Err(m)) => return immediate_err(m),
        };
        let payload = ProjectIdParams {
            profile: prof.clone(),
            id,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_GET, &payload)
    }

    /// Calls `projects.add_folder` (`ProjectsAddFolderParams` -> `ProjectResult`).
    pub fn projects_add_folder(
        &mut self,
        profile: Option<&str>,
        id: &str,
        path: &str,
        label: Option<&str>,
        is_primary: bool,
    ) -> Reply {
        let (prof, id, path, label) = match (
            clean_profile(profile),
            clean_project_id(id),
            clean_folder_path(path),
            clean_label(label),
        ) {
            (Ok(p), Ok(id), Ok(path), Ok(label)) => (p, id, path, label),
            (Err(m), _, _, _) | (_, Err(m), _, _) | (_, _, Err(m), _) | (_, _, _, Err(m)) => {
                return immediate_err(m);
            }
        };
        let payload = ProjectsAddFolderParams {
            profile: prof.clone(),
            id,
            path,
            label,
            is_primary,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_ADD_FOLDER, &payload)
    }

    /// Calls `projects.remove_folder` (`ProjectFolderParams` -> `ProjectResult`).
    pub fn projects_remove_folder(&mut self, profile: Option<&str>, id: &str, path: &str) -> Reply {
        let (prof, id, path) = match (
            clean_profile(profile),
            clean_project_id(id),
            clean_folder_path(path),
        ) {
            (Ok(p), Ok(id), Ok(path)) => (p, id, path),
            (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => return immediate_err(m),
        };
        let payload = ProjectFolderParams {
            profile: prof.clone(),
            id,
            path,
        };
        self.send_typed(
            prof.as_deref(),
            PortalProject::METHOD_REMOVE_FOLDER,
            &payload,
        )
    }

    /// Calls `projects.set_primary` (`ProjectFolderParams` -> `ProjectResult`).
    pub fn projects_set_primary(&mut self, profile: Option<&str>, id: &str, path: &str) -> Reply {
        let (prof, id, path) = match (
            clean_profile(profile),
            clean_project_id(id),
            clean_folder_path(path),
        ) {
            (Ok(p), Ok(id), Ok(path)) => (p, id, path),
            (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => return immediate_err(m),
        };
        let payload = ProjectFolderParams {
            profile: prof.clone(),
            id,
            path,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_SET_PRIMARY, &payload)
    }

    /// Calls `projects.archive` (`ProjectsArchiveParams` -> `ProjectsPayload`).
    pub fn projects_archive(&mut self, profile: Option<&str>, id: &str, restore: bool) -> Reply {
        let (prof, id) = match (clean_profile(profile), clean_project_id(id)) {
            (Ok(p), Ok(id)) => (p, id),
            (Err(m), _) | (_, Err(m)) => return immediate_err(m),
        };
        let payload = ProjectsArchiveParams {
            profile: prof.clone(),
            id,
            restore,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_ARCHIVE, &payload)
    }

    /// Calls `projects.set_active` (`ProjectsSetActiveParams` -> `ActiveIdResult`).
    /// Pass `id = None` to clear the active project.
    pub fn projects_set_active(&mut self, profile: Option<&str>, id: Option<&str>) -> Reply {
        let prof = match clean_profile(profile) {
            Ok(p) => p,
            Err(msg) => return immediate_err(msg),
        };
        let id = match id.map(clean_project_id).transpose() {
            Ok(id) => id,
            Err(msg) => return immediate_err(msg),
        };
        let payload = ProjectsSetActiveParams {
            profile: prof.clone(),
            id,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_SET_ACTIVE, &payload)
    }

    /// Calls `projects.for_cwd` (`ProjectsForCwdParams` -> `ProjectsForCwdResult`).
    /// `None` or blank `cwd` resolves the gateway's default completion cwd.
    pub fn projects_for_cwd(&mut self, profile: Option<&str>, cwd: Option<&str>) -> Reply {
        let prof = match clean_profile(profile) {
            Ok(p) => p,
            Err(msg) => return immediate_err(msg),
        };
        let cwd = match trimmed_opt(cwd).map(clean_folder_path).transpose() {
            Ok(cwd) => cwd,
            Err(msg) => return immediate_err(msg),
        };
        let payload = ProjectsForCwdParams {
            profile: prof.clone(),
            cwd,
        };
        self.send_typed(prof.as_deref(), PortalProject::METHOD_FOR_CWD, &payload)
    }

    /// Calls `projects.discover_repos` (`ProjectsDiscoverReposParams` -> `ProjectsDiscoverReposResult`).
    pub fn projects_discover_repos(&mut self, profile: Option<&str>, scan: bool) -> Reply {
        let prof = match clean_profile(profile) {
            Ok(p) => p,
            Err(msg) => return immediate_err(msg),
        };
        let payload = ProjectsDiscoverReposParams {
            profile: prof.clone(),
            scan,
        };
        self.send_typed(
            prof.as_deref(),
            PortalProject::METHOD_DISCOVER_REPOS,
            &payload,
        )
    }

    /// Calls `projects.record_repos` (`ProjectsRecordReposParams` -> `ProjectsRecordReposResult`).
    pub fn projects_record_repos(
        &mut self,
        profile: Option<&str>,
        repos: Option<&[Value]>,
        discovery_policy: Option<&Value>,
    ) -> Reply {
        let (prof, repos, discovery_policy) = match (
            clean_profile(profile),
            clean_repo_entries(repos),
            clean_discovery_policy(discovery_policy),
        ) {
            (Ok(p), Ok(r), Ok(dp)) => (p, r, dp),
            (Err(m), _, _) | (_, Err(m), _) | (_, _, Err(m)) => return immediate_err(m),
        };
        let payload = ProjectsRecordReposParams {
            profile: prof.clone(),
            repos,
            discovery_policy,
        };
        self.send_typed(
            prof.as_deref(),
            PortalProject::METHOD_RECORD_REPOS,
            &payload,
        )
    }
}
