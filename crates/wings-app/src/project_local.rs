//! Edits the cached project rows in place, so a mutation never reads the lists again.

use wings_protocol::{remote_owner, sidebar_model::PortalProject};

use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// The rows a local preview replaced, by agent and place, and the agents it added one to.
#[derive(Default)]
pub(crate) struct Undo(Vec<(String, usize, PortalProject)>, Vec<(String, String)>);

impl Undo {
    /// Puts back only the rows this mutation touched, keeping other changes made since.
    pub(crate) fn restore(self, ws: &mut WingsWorkspace) {
        for (profile, id) in self.1 {
            if let Some(list) = ws.live.cached_projects.get_mut(&profile) {
                list.retain(|p| p.id != id);
            }
        }
        for (profile, at, project) in self.0 {
            let list = ws.live.cached_projects.entry(profile).or_default();
            match list.iter_mut().find(|p| p.id == project.id) {
                Some(row) => *row = project,
                None => list.insert(at.min(list.len()), project),
            }
        }
    }
}

/// Agents showing `id` when `profile` changes it: `profile`, plus those sharing the project.
fn holders(ws: &WingsWorkspace, profile: &str, id: &str) -> Vec<String> {
    let own = norm_profile(profile);
    let shared: Vec<String> = find(ws, profile, id)
        .and_then(|p| p.agents.clone())
        .unwrap_or_default();
    ws.live
        .cached_projects
        .keys()
        .filter(|k| {
            let k = norm_profile(k);
            k == own || same_machine(k, own) && has(&shared, k)
        })
        .cloned()
        .collect()
}

pub(crate) fn find<'a>(
    ws: &'a WingsWorkspace,
    profile: &str,
    id: &str,
) -> Option<&'a PortalProject> {
    let want = norm_profile(profile);
    ws.live
        .cached_projects
        .iter()
        .filter(|(k, _)| norm_profile(k) == want)
        .find_map(|(_, list)| list.iter().find(|p| p.id == id))
}

/// Previews `change` on the project wherever this machine shows it.
pub(crate) fn edit(
    ws: &mut WingsWorkspace,
    profile: &str,
    id: &str,
    change: impl Fn(&mut PortalProject),
) -> Undo {
    let mut undo = Undo::default();
    for key in holders(ws, profile, id) {
        let Some(list) = ws.live.cached_projects.get_mut(&key) else {
            continue;
        };
        if let Some(at) = list.iter().position(|p| p.id == id) {
            undo.0.push((key, at, list[at].clone()));
            change(&mut list[at]);
        }
    }
    undo
}

fn remove_from(ws: &mut WingsWorkspace, keys: Vec<String>, id: &str) -> Undo {
    let mut undo = Undo::default();
    for key in keys {
        let Some(list) = ws.live.cached_projects.get_mut(&key) else {
            continue;
        };
        if let Some(at) = list.iter().position(|p| p.id == id) {
            undo.0.push((key, at, list.remove(at)));
        }
    }
    undo
}

/// Removes the project for every agent sharing it.
pub(crate) fn remove(ws: &mut WingsWorkspace, profile: &str, id: &str) -> Undo {
    let keys = holders(ws, profile, id);
    remove_from(ws, keys, id)
}

fn same_machine(a: &str, b: &str) -> bool {
    remote_owner::decode(a).map(|v| v.0) == remote_owner::decode(b).map(|v| v.0)
}
fn has(names: &[String], key: &str) -> bool {
    let name = remote_owner::wire_profile(norm_profile(key));
    names.iter().any(|p| p.trim().eq_ignore_ascii_case(name))
}

/// A membership edit is scoped to one machine and the previous and new members, not every
/// project with this id. A newly joined agent never inherits somebody else's chats.
pub(crate) struct Sharing {
    owner: String,
    original: PortalProject,
    next: Vec<String>,
}
impl Sharing {
    pub(crate) fn new(
        ws: &WingsWorkspace,
        profile: &str,
        id: &str,
        next: Vec<String>,
    ) -> Option<Self> {
        Some(Self {
            owner: profile.into(),
            original: find(ws, profile, id)?.clone(),
            next,
        })
    }
    pub(crate) fn affected(&self, key: &str) -> bool {
        norm_profile(key) == self.owner
            || same_machine(key, &self.owner)
                && (has(&self.next, key)
                    || self.original.agents.as_ref().is_some_and(|a| has(a, key)))
    }
    pub(crate) fn removed(&self, key: &str, id: &str) -> bool {
        self.original.id == id && self.affected(key) && !has(&self.next, key)
    }
    pub(crate) fn apply(
        &self,
        projects: &mut std::collections::HashMap<String, Vec<PortalProject>>,
    ) -> Undo {
        let mut undo = Undo::default();
        let id = &self.original.id;
        for (key, rows) in projects.iter_mut().filter(|(k, _)| self.affected(k)) {
            let joined = has(&self.next, key);
            if let Some(at) = rows.iter().position(|p| p.id == *id) {
                undo.0.push((key.clone(), at, rows[at].clone()));
                if joined {
                    rows[at].agents = Some(self.next.clone());
                } else {
                    rows.remove(at);
                }
            } else if joined {
                let mut row = self.original.clone();
                row.profile = Some(key.clone());
                row.agents = Some(self.next.clone());
                row.session_ids.clear();
                row.repos.clear();
                row.session_count = None;
                rows.push(row);
                undo.1.push((key.clone(), id.clone()));
            }
        }
        undo
    }
    pub(crate) fn confirm(&self, ws: &mut WingsWorkspace) {
        self.apply(&mut ws.live.cached_projects);
        let keys = ws
            .live
            .cached_projects
            .keys()
            .filter(|k| self.affected(k))
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            ws.live.projects_rpc.invalidate_listed(&key);
            if let Some(seq) = ws.live.projects_fetch_seq.get_mut(&key) {
                *seq = seq.wrapping_add(1);
            }
            if self.removed(&key, &self.original.id) {
                forget_sessions(ws, &key, &self.original.id);
                ws.live
                    .project_session_req
                    .remove(&(key.clone(), self.original.id.clone()));
            }
            if remote_owner::is_remote(&key) {
                crate::remote_chats::show_projects(ws, &key);
            }
        }
    }
}

/// Applies the server's version of a project, adding it when `create` is set.
pub(crate) fn upsert(
    ws: &mut WingsWorkspace,
    profile: &str,
    project: &PortalProject,
    create: bool,
) {
    let want = norm_profile(profile).to_owned();
    let sharing = project.agents.clone().unwrap_or_default();
    if create {
        let shares = |k: &str| k == want || same_machine(k, &want) && has(&sharing, k);
        if !ws
            .live
            .cached_projects
            .keys()
            .any(|k| norm_profile(k) == want)
        {
            ws.live.cached_projects.insert(want.clone(), Vec::new());
        }
        for (key, list) in &mut ws.live.cached_projects {
            if shares(norm_profile(key)) && !list.iter().any(|p| p.id == project.id) {
                let mut row = project.clone();
                row.profile = Some(key.clone());
                list.push(row);
            }
        }
    }
    for key in holders(ws, profile, &project.id) {
        crate::project_rpcs_ext::patch_cached_project(ws, &key, project);
    }
}

/// Drops the loaded chats of a project that is gone.
pub(crate) fn forget_sessions(ws: &mut WingsWorkspace, profile: &str, id: &str) -> bool {
    let want = norm_profile(profile);
    let gone = |k: &(String, String)| norm_profile(&k.0) == want && k.1 == id;
    ws.live.cached_project_sessions.retain(|k, _| !gone(k));
    let before = ws.live.fetched_project_sessions.len();
    ws.live.fetched_project_sessions.retain(|k| !gone(k));
    before != ws.live.fetched_project_sessions.len()
}
