//! Edits the cached project rows in place, so a mutation never reads the lists again.

use wings_protocol::sidebar_model::PortalProject;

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
            k == own || shared.iter().any(|a| norm_profile(a) == k)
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

/// Shows the project to the agents `next` and to no other of this machine.
pub(crate) fn share(ws: &mut WingsWorkspace, profile: &str, id: &str, next: &[String]) -> Undo {
    let sees = |key: &str| {
        next.iter()
            .any(|a| norm_profile(a).eq_ignore_ascii_case(key))
    };
    let mut undo = edit(ws, profile, id, |p| p.agents = Some(next.to_vec()));
    let Some(project) = find(ws, profile, id).cloned() else {
        return undo;
    };
    for (key, list) in &mut ws.live.cached_projects {
        if wings_protocol::remote_owner::is_remote(key) {
            continue;
        }
        let at = list.iter().position(|p| p.id == id);
        match (at, sees(norm_profile(key))) {
            // `edit` kept the row as it was.
            (Some(at), false) => drop(list.remove(at)),
            (None, true) => {
                let mut row = project.clone();
                row.profile = Some(key.clone());
                list.push(row);
                undo.1.push((key.clone(), id.to_owned()));
            }
            _ => {}
        }
    }
    undo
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
        let shares = |k: &str| k == want || sharing.iter().any(|a| norm_profile(a) == k);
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
