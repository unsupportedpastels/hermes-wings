//! Explicit Portal project filtering, wire deserialization, and membership counts
//! matching Hermes Desktop `519585b` (`portal-projects.ts`, `portal-projects-sync.ts`).

use super::nfc::normalize_nfc;
use super::{SidebarSession, is_visible_active_session, opt_bool, opt_default, trimmed_opt};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

#[path = "projects_rpc.rs"]
mod rpc;
#[path = "worktree_tags.rs"]
mod worktree_tags;
pub use worktree_tags::{WorktreeTag, worktree_tags};

fn deserialize_opt_folders<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum FolderEntry {
        Path(String),
        Object { path: String },
    }

    Ok(
        Option::<Vec<FolderEntry>>::deserialize(deserializer)?.map(|entries| {
            entries
                .into_iter()
                .map(|entry| match entry {
                    FolderEntry::Path(path) | FolderEntry::Object { path } => path,
                })
                .collect()
        }),
    )
}

/// Synthetic Home bucket ID emitted by `projects.tree` (`tui_gateway/project_tree.py:30`).
pub const NO_PROJECT_ID: &str = "__no_project__";
/// JSON-RPC method name for updating the set of agents sharing a project
/// (`6ecdb1f5:tui_gateway/contracts/projects_pets.py:145`).
pub const PROJECTS_SET_AGENTS_METHOD: &str = "projects.set_agents";

/// Parameters for `projects.set_agents` (`6ecdb1f5:ProjectsSetAgentsParams`).
/// `agents` is the full non-empty set of profiles the project should be shared with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectsSetAgentsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub id: String,
    pub agents: Vec<String>,
}

/// Minimal lane node inside [`ProjectRepoNode`] (`projects.tree` wire shape).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectLaneNode {
    pub path: Option<String>,
    /// Branch or worktree the lane checks out.
    #[serde(
        deserialize_with = "opt_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub label: String,
    /// `Some(false)` for a plain folder.
    #[serde(rename = "isGit", skip_serializing_if = "Option::is_none")]
    pub is_git: Option<bool>,
    /// One lane for the worktrees of all kanban tasks.
    #[serde(rename = "isKanban", deserialize_with = "opt_bool")]
    pub is_kanban: bool,
    /// The lane's own chats, as far as the project list carries them.
    #[serde(
        deserialize_with = "opt_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub sessions: Vec<LaneSession>,
}

/// A chat inside a [`ProjectLaneNode`], by its ids only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct LaneSession {
    #[serde(deserialize_with = "opt_default")]
    pub id: String,
    #[serde(rename = "_lineage_root_id", skip_serializing_if = "Option::is_none")]
    pub lineage_root_id: Option<String>,
}

/// Minimal repo node inside [`PortalProject`] (`projects.tree` wire shape).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectRepoNode {
    pub path: Option<String>,
    #[serde(deserialize_with = "opt_default")]
    pub groups: Vec<ProjectLaneNode>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortalProject {
    pub id: String,
    pub connection_id: Option<String>,
    pub profile: Option<String>,
    #[serde(deserialize_with = "opt_default")]
    pub slug: String,
    #[serde(alias = "label", deserialize_with = "opt_default")]
    pub name: String,
    #[serde(alias = "path")]
    pub primary_path: Option<String>,
    /// Optional project glyph slug (`28e866ada7:store/portal-projects.ts:34,51`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Optional project glyph color (`28e866ada7:store/portal-projects.ts:33,50`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Declared folder roots from `28e866ada7` `ProjectTreeNode.folders` (strings)
    /// or `ProjectInfo.folders` / `/api/projects` (`{path, ...}` objects).
    /// `None` means absent/null (auto project, Home, or older backend).
    #[serde(
        default,
        deserialize_with = "deserialize_opt_folders",
        skip_serializing_if = "Option::is_none"
    )]
    pub folders: Option<Vec<String>>,
    /// Repo/worktree lane nodes used when matching linked worktree `cwd`s.
    #[serde(
        default,
        deserialize_with = "opt_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub repos: Vec<ProjectRepoNode>,
    /// Profiles this project is shared with (`6ecdb1f5:ProjectInfo.agents`).
    /// `None` when absent/null (older backend or unshared snapshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
    #[serde(deserialize_with = "opt_bool")]
    pub archived: bool,
    #[serde(alias = "isAuto", deserialize_with = "opt_bool")]
    pub is_auto: bool,
    #[serde(alias = "isNoProject", deserialize_with = "opt_bool")]
    pub is_no_project: bool,
    #[serde(alias = "sessionCount")]
    pub session_count: Option<usize>,
    #[serde(alias = "sessionIds", deserialize_with = "opt_default")]
    pub session_ids: Vec<String>,
}

impl PortalProject {
    /// True for explicit stored projects (`519585b:portal-projects-sync.ts:994`),
    /// excluding auto-discovered repo nodes (`isAuto`) and the Home bucket (`isNoProject`).
    pub fn is_explicit(&self) -> bool {
        !self.is_auto && !self.is_no_project && self.id.trim() != NO_PROJECT_ID
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveProjectSummary {
    pub project: PortalProject,
    pub visible_count: usize,
}

fn resolve_project_id<'a>(
    session: &'a SidebarSession,
    active_ids: &HashSet<&str>,
    owner_map: &HashMap<&str, &'a str>,
) -> Option<&'a str> {
    match session.project_id.as_deref().map(str::trim) {
        Some("") => None,
        Some(pid) if active_ids.contains(pid) => Some(pid),
        Some(_) | None => owner_map.get(session.id.as_str()).copied(),
    }
}

/// Maps `session_id -> project_id` for active, non-archived explicit projects that
/// carry `sessionIds` from `projects.tree`.
pub fn explicit_project_owner_map(projects: &[PortalProject]) -> HashMap<&str, &str> {
    let mut owners = HashMap::new();
    for proj in projects.iter().filter(|p| !p.archived && p.is_explicit()) {
        for sid in &proj.session_ids {
            if let Some(id) = trimmed_opt(Some(sid)) {
                owners.entry(id).or_insert(proj.id.as_str());
            }
        }
    }
    owners
}

/// Merges `projects.project_sessions` pages for `active_profile` into `core_sessions`:
/// skips synthetic Home (`__no_project__`) and `isAuto` buckets, enriches existing
/// `session.list` rows in place so `project_id`/`git_branch`/`last_active`/flags are
/// preserved, appends unseen explicit-project rows, and backfills `None` `project_id`
/// values from `projects.tree` `sessionIds` without overwriting `Some("")` detaches.
pub fn merge_explicit_project_sessions(
    core_sessions: &mut Vec<SidebarSession>,
    projects: &[PortalProject],
    cached: &HashMap<(String, String), Vec<SidebarSession>>,
    active_profile: &str,
    mut on_touch: impl FnMut(&mut SidebarSession),
) {
    let non_explicit: HashSet<&str> = projects
        .iter()
        .filter(|p| !p.is_explicit())
        .map(|p| p.id.trim())
        .chain(std::iter::once(NO_PROJECT_ID))
        .collect();
    let mut index: HashMap<String, usize> = core_sessions
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();
    for ((prof, proj_id), rows) in cached {
        if prof != active_profile || non_explicit.contains(proj_id.trim()) {
            continue;
        }
        for row in rows {
            if let Some(&idx) = index.get(&row.id) {
                core_sessions[idx].enrich_from(row);
                on_touch(&mut core_sessions[idx]);
            } else {
                let mut merged = row.clone();
                on_touch(&mut merged);
                index.insert(merged.id.clone(), core_sessions.len());
                core_sessions.push(merged);
            }
        }
    }
    let owners = explicit_project_owner_map(projects);
    for s in core_sessions.iter_mut() {
        if s.project_id.is_none()
            && let Some(&pid) = owners.get(s.id.as_str())
        {
            s.project_id = Some(pid.to_owned());
        }
    }
}

fn project_matches_profile(proj: &PortalProject, want_lower: &str) -> bool {
    let mut has_agent = false;
    if let Some(agents) = proj.agents.as_deref() {
        for agent in agents.iter().filter_map(|a| trimmed_opt(Some(a))) {
            has_agent = true;
            if agent.to_lowercase() == want_lower {
                return true;
            }
        }
    }
    // `6ecdb1f5:ProjectInfo` omits `profile` and carries the full `agents` list; only fold an
    // absent/blank `profile` to `"default"` when `agents` is absent/empty (legacy/unshared rows).
    let owner = trimmed_opt(proj.profile.as_deref()).or((!has_agent).then_some("default"));
    owner.is_some_and(|p| p.to_lowercase() == want_lower)
}

/// Compute active (non-archived, explicit) projects and their visible unpinned chat
/// counts (`portal-projects.ts:261,1207-1208,1350`, `portal-projects-sync.ts:994`).
/// Matches when `profile` matches the project's owning `profile` or `agents` list
/// (`6ecdb1f5:portal-projects-sync.ts:1405-1410,1438-1439`, `hermes_cli/projects_db.py:540-551`),
/// trimmed and lowercased (`6ecdb1f5:hermes_cli/profiles.py:388-393`).
pub fn active_portal_projects(
    projects: &[PortalProject],
    sessions: &[SidebarSession],
    profile: Option<&str>,
    connection_id: Option<&str>,
) -> Vec<ActiveProjectSummary> {
    let want_p = trimmed_opt(profile);
    let want_p_lower = want_p.map(str::to_lowercase);
    let want_c = trimmed_opt(connection_id);
    let explicit: Vec<&PortalProject> = projects
        .iter()
        .filter(|proj| {
            let pc = proj.connection_id.as_deref().map(str::trim).unwrap_or("");
            !proj.archived
                && proj.is_explicit()
                && want_p_lower
                    .as_deref()
                    .is_none_or(|p| project_matches_profile(proj, p))
                && want_c.is_none_or(|c| pc == c)
        })
        .collect();
    let active_ids: HashSet<&str> = explicit.iter().map(|p| p.id.trim()).collect();
    let mut owner_map: HashMap<&str, &str> = HashMap::new();
    for proj in &explicit {
        let pid = proj.id.trim();
        for sid in &proj.session_ids {
            if let Some(id) = trimmed_opt(Some(sid)) {
                owner_map.entry(id).or_insert(pid);
            }
        }
    }
    let (mut counts, mut excluded): (HashMap<&str, usize>, HashMap<&str, usize>) =
        (HashMap::new(), HashMap::new());
    for s in sessions {
        if want_p.is_some_and(|p| s.normalized_profile() != p)
            || want_c.is_some_and(|c| s.normalized_connection() != c)
        {
            continue;
        }
        let pid = resolve_project_id(s, &active_ids, &owner_map);
        let backend_pid = owner_map.get(s.id.as_str()).copied();
        if let Some(bp) = backend_pid
            && pid != Some(bp)
        {
            *excluded.entry(bp).or_insert(0) += 1;
        }
        if let Some(pid) = pid {
            if s.pinned || !is_visible_active_session(s) {
                if backend_pid == Some(pid) {
                    *excluded.entry(pid).or_insert(0) += 1;
                }
            } else {
                *counts.entry(pid).or_insert(0) += 1;
            }
        }
    }
    explicit
        .into_iter()
        .map(|proj| {
            let pid = proj.id.trim();
            let loaded = counts.get(pid).copied().unwrap_or(0);
            let visible_count = proj.session_count.map_or(loaded, |n| {
                let drop_n = excluded.get(pid).copied().unwrap_or(0);
                loaded.max(n.saturating_sub(drop_n))
            });
            ActiveProjectSummary {
                visible_count,
                project: proj.clone(),
            }
        })
        .collect()
}

/// True for Windows drive-letter (`C:\...`, `C:/...`), UNC (`\\srv`, `//srv`),
/// or backslash-rooted paths (`28e866ada7:workspace-groups.ts:121`).
pub fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with('\\')
        || path.starts_with("//")
}

fn comparison_segments(path: &str) -> Vec<String> {
    let win = is_windows_path(path);
    path.trim_end_matches(['/', '\\'])
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            let norm = normalize_nfc(seg);
            if win {
                norm.to_lowercase()
            } else {
                norm.into_owned()
            }
        })
        .collect()
}

/// Segment depth of `path`, counted identically to [`is_path_under`]
/// (`28e866ada7:workspace-groups.ts:142`).
pub fn path_depth(path: &str) -> usize {
    comparison_segments(path).len()
}

/// True when `target` is equal to or nested underneath `folder`, using NFC-normalized
/// segments, separator/trailing-slash normalization, and Windows-only case folding
/// (`28e866ada7:workspace-groups.ts:427-436`).
pub fn is_path_under(folder: &str, target: &str) -> bool {
    let f = comparison_segments(folder);
    let t = comparison_segments(target);
    !f.is_empty() && f.len() <= t.len() && f.iter().zip(&t).all(|(a, b)| a == b)
}

fn project_owned_paths(project: &PortalProject) -> Vec<(&str, usize)> {
    let Some(folders) = project.folders.as_deref() else {
        let mut owned = Vec::new();
        for p in project
            .primary_path
            .as_deref()
            .into_iter()
            .chain(project.repos.iter().flat_map(|r| {
                r.path
                    .as_deref()
                    .into_iter()
                    .chain(r.groups.iter().filter_map(|g| g.path.as_deref()))
            }))
        {
            if let Some(t) = trimmed_opt(Some(p)) {
                owned.push((t, path_depth(t)));
            }
        }
        return owned;
    };
    let declared: Vec<&str> = project
        .primary_path
        .as_deref()
        .into_iter()
        .chain(folders.iter().map(String::as_str))
        .filter_map(|p| trimmed_opt(Some(p)))
        .collect();
    let mut owned: Vec<(&str, usize)> = declared.iter().map(|&p| (p, path_depth(p))).collect();
    for repo in &project.repos {
        let Some(repo_path) = trimmed_opt(repo.path.as_deref()) else {
            continue;
        };
        let Some(root_depth) = declared
            .iter()
            .filter(|&&dir| is_path_under(dir, repo_path))
            .map(|&dir| path_depth(dir))
            .max()
        else {
            continue;
        };
        owned.push((repo_path, root_depth));
        for group in &repo.groups {
            if let Some(gp) = trimmed_opt(group.path.as_deref()) {
                owned.push((gp, root_depth));
            }
        }
    }
    owned
}

/// Returns the project owning `cwd`: deepest declared root wins, then deepest
/// matched path (`28e866ada7:store/project-cwd-match.ts:51-77`).
pub fn project_for_cwd<'a>(projects: &'a [PortalProject], cwd: &str) -> Option<&'a PortalProject> {
    let target = trimmed_opt(Some(cwd))?;
    let mut best: Option<(&'a PortalProject, usize, usize)> = None;
    for project in projects {
        for (path, root_depth) in project_owned_paths(project) {
            if !is_path_under(path, target) {
                continue;
            }
            let depth = path_depth(path);
            let wins = match best {
                None => true,
                Some((_, best_root, best_depth)) => {
                    root_depth > best_root || (root_depth == best_root && depth > best_depth)
                }
            };
            if wins {
                best = Some((project, root_depth, depth));
            }
        }
    }
    best.map(|(project, _, _)| project)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proj(id: &str, profile: Option<&str>, agents: Option<&[&str]>) -> PortalProject {
        PortalProject {
            id: id.into(),
            profile: profile.map(str::to_owned),
            agents: agents.map(|list| list.iter().map(|&s| s.to_owned()).collect()),
            ..Default::default()
        }
    }

    fn ids(list: &[ActiveProjectSummary]) -> Vec<&str> {
        list.iter().map(|s| s.project.id.as_str()).collect()
    }

    #[test]
    fn active_projects_include_owned_and_shared_agents_and_scope_counts() {
        let mut archived_shared = proj("p_arch", Some("default"), Some(&["default", "ops"]));
        archived_shared.archived = true;
        let mut auto_shared = proj("p_auto", Some("default"), Some(&["default", "ops"]));
        auto_shared.is_auto = true;
        let mut remote_shared = proj("p_remote", Some("default"), Some(&["default", "ops"]));
        remote_shared.connection_id = Some("conn-a".into());
        let projects = vec![
            proj("p_owned", Some("default"), None),
            proj("p_shared", Some("default"), Some(&["default", "ops"])),
            proj("p_peer", Some("alpha"), Some(&["beta"])),
            archived_shared,
            auto_shared,
            remote_shared,
        ];
        let sessions = vec![
            SidebarSession {
                id: "s_def".into(),
                profile: Some("default".into()),
                project_id: Some("p_shared".into()),
                ..Default::default()
            },
            SidebarSession {
                id: "s_ops".into(),
                profile: Some("ops".into()),
                project_id: Some("p_shared".into()),
                ..Default::default()
            },
        ];

        assert_eq!(
            ids(&active_portal_projects(
                &projects,
                &sessions,
                Some("default"),
                None
            )),
            vec!["p_owned", "p_shared", "p_remote"]
        );
        let ops = active_portal_projects(&projects, &sessions, Some("ops"), None);
        assert_eq!(ids(&ops), vec!["p_shared", "p_remote"]);
        assert_eq!(ops[0].visible_count, 1);
        assert_eq!(
            ids(&active_portal_projects(
                &projects,
                &[],
                Some("ops"),
                Some("conn-a")
            )),
            vec!["p_remote"]
        );
        assert!(active_portal_projects(&projects, &[], Some("ops"), Some("conn-b")).is_empty());
        assert_eq!(
            ids(&active_portal_projects(&projects, &[], Some("alpha"), None)),
            vec!["p_peer"]
        );
        assert_eq!(
            ids(&active_portal_projects(&projects, &[], Some("beta"), None)),
            vec!["p_peer"]
        );
        assert!(active_portal_projects(&projects, &[], Some("scout"), None).is_empty());
    }

    #[test]
    fn active_projects_agents_none_empty_case_and_default_normalization() {
        let projects = vec![
            proj("p_alpha_none", Some("alpha"), None),
            proj("p_alpha_empty", Some("alpha"), Some(&[])),
            proj("p_alpha_blank_agent", Some("alpha"), Some(&["   "])),
            proj("p_def_none", None, None),
            proj("p_def_empty", Some("  "), Some(&[])),
            proj("p_def_blank_agent", None, Some(&[" "])),
            proj("p_ops_wire", None, Some(&["ops"])),
            proj("p_mixed", Some("gamma"), Some(&["  Ops ", "Default"])),
            proj("p_title_owner", Some(" Default "), None),
        ];

        assert_eq!(
            ids(&active_portal_projects(
                &projects,
                &[],
                Some("  ALPHA "),
                None
            )),
            vec!["p_alpha_none", "p_alpha_empty", "p_alpha_blank_agent"]
        );
        assert_eq!(
            ids(&active_portal_projects(
                &projects,
                &[],
                Some("default"),
                None
            )),
            vec![
                "p_def_none",
                "p_def_empty",
                "p_def_blank_agent",
                "p_mixed",
                "p_title_owner",
            ]
        );
        assert_eq!(
            ids(&active_portal_projects(
                &projects,
                &[],
                Some("Default"),
                None
            )),
            vec![
                "p_def_none",
                "p_def_empty",
                "p_def_blank_agent",
                "p_mixed",
                "p_title_owner",
            ]
        );
        assert_eq!(
            ids(&active_portal_projects(&projects, &[], Some("OPS"), None)),
            vec!["p_ops_wire", "p_mixed"]
        );
        assert_eq!(
            ids(&active_portal_projects(&projects, &[], None, None)).len(),
            projects.len()
        );
        assert_eq!(
            ids(&active_portal_projects(&projects, &[], Some("  "), None)).len(),
            projects.len()
        );
    }
}
