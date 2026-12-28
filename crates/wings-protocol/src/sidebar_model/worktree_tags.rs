//! Which branch or worktree each chat of a project works in (`portal-project-worktree-tags.ts`).

use std::collections::{HashMap, HashSet};

use super::{PortalProject, ProjectLaneNode};
use crate::sidebar_model::SidebarSession;

/// The branch beside a chat's title, and the folder that checks it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeTag {
    pub branch: String,
    pub folder: String,
}

/// A lane with its folder cleaned once for every chat.
struct Lane<'a> {
    node: &'a ProjectLaneNode,
    folder: String,
}

fn clean(path: Option<&str>) -> String {
    let path = path.unwrap_or_default().trim().replace('\\', "/");
    path.trim_end_matches('/').to_owned()
}

/// The `.worktrees` folder of a kanban task's checkout (`<repo>/.worktrees/t_<hex>`).
fn kanban_folder(path: &str) -> Option<&str> {
    let (folder, task) = path.rsplit_once('/')?;
    let hex = task.strip_prefix("t_")?;
    let is_task = !hex.is_empty() && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (is_task && folder.ends_with("/.worktrees")).then_some(folder)
}

fn holds(lane: &Lane<'_>, path: &str) -> bool {
    if lane.node.is_kanban {
        return kanban_folder(path) == Some(lane.folder.as_str());
    }
    let rest = path.strip_prefix(lane.folder.as_str());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The lane listing the chat, else the deepest folder around its checkout, else its branch.
fn lane_of(
    chat: &SidebarSession,
    lanes: &[Lane<'_>],
    listed: &HashMap<&str, usize>,
) -> Option<usize> {
    let ids = std::iter::once(chat.id.as_str())
        .chain(chat.lineage_root_id.as_deref())
        .chain(chat.lineage_ids.iter().map(String::as_str));
    if let Some(at) = ids.filter_map(|id| listed.get(id)).next() {
        return Some(*at);
    }
    let path = clean(chat.cwd.as_deref());
    let branch = chat.git_branch.as_deref().map_or("", str::trim);
    let on_branch = |at: &usize| !branch.is_empty() && lanes[*at].node.label == branch;
    let around: Vec<usize> = (0..lanes.len())
        .filter(|&at| !path.is_empty() && !lanes[at].folder.is_empty() && holds(&lanes[at], &path))
        .collect();
    let deepest = around.iter().map(|&at| lanes[at].folder.len()).max();
    let mut best = around
        .into_iter()
        .filter(|&at| Some(lanes[at].folder.len()) == deepest);
    // Branches of the main checkout share its folder: the recorded branch decides.
    let first = best.clone().next();
    if first.is_some() {
        return best.find(on_branch).or(first);
    }
    (0..lanes.len()).find(on_branch)
}

/// Tags for the chats of `project`, by chat id. Empty unless its chats work in two places or more.
pub fn worktree_tags(
    project: &PortalProject,
    chats: &[SidebarSession],
) -> HashMap<String, WorktreeTag> {
    let groups = project.repos.iter().flat_map(|repo| &repo.groups);
    let lanes: Vec<Lane<'_>> = groups
        .filter(|lane| lane.is_git != Some(false) && !lane.label.trim().is_empty())
        .map(|node| Lane {
            node,
            folder: clean(node.path.as_deref()),
        })
        .collect();
    if lanes.len() < 2 || chats.len() < 2 {
        return HashMap::new();
    }
    let mut listed = HashMap::new();
    for (at, lane) in lanes.iter().enumerate() {
        for chat in &lane.node.sessions {
            listed.insert(chat.id.as_str(), at);
            if let Some(root) = chat.lineage_root_id.as_deref() {
                listed.insert(root, at);
            }
        }
    }
    let found: Vec<(&SidebarSession, usize)> = chats
        .iter()
        .filter_map(|chat| Some((chat, lane_of(chat, &lanes, &listed)?)))
        .collect();
    let places: HashSet<usize> = found.iter().map(|(_, at)| *at).collect();
    if places.len() < 2 {
        return HashMap::new();
    }
    let tag = |(chat, at): (&SidebarSession, usize)| {
        let lane = &lanes[at];
        let folder = if lane.folder.is_empty() {
            clean(chat.cwd.as_deref())
        } else {
            lane.folder.clone()
        };
        let branch = lane.node.label.clone();
        (chat.id.clone(), WorktreeTag { branch, folder })
    };
    found.into_iter().map(tag).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(repos: serde_json::Value) -> PortalProject {
        serde_json::from_value(serde_json::json!({ "id": "p", "repos": repos })).unwrap()
    }

    fn chat(id: &str, cwd: &str, branch: Option<&str>) -> SidebarSession {
        SidebarSession {
            id: id.into(),
            cwd: Some(cwd.into()),
            git_branch: branch.map(str::to_owned),
            ..SidebarSession::default()
        }
    }

    fn tags(project: &PortalProject, chats: &[SidebarSession]) -> Vec<(String, String)> {
        let tags = worktree_tags(project, chats).into_iter();
        let mut tags: Vec<_> = tags.map(|(id, tag)| (id, tag.branch)).collect();
        tags.sort();
        tags
    }

    fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
        let own = |(a, b): &(&str, &str)| ((*a).to_owned(), (*b).to_owned());
        want.iter().map(own).collect()
    }

    #[test]
    fn chats_get_the_branch_of_the_deepest_checkout_around_them() {
        let project = project(serde_json::json!([{ "groups": [
            { "id": "a", "label": "main", "path": "/srv/app/" },
            { "id": "b", "label": "fix", "path": "/srv/app/.worktrees/fix" },
            { "id": "c", "label": "other", "path": "/srv/app", "sessions": [{ "id": "listed" }] },
        ]}]));
        let chats = [
            chat("one", "/srv/app/src", None),
            chat("two", "/srv/app/.worktrees/fix/src", None),
            chat("three", "/srv/app", Some("other")),
            chat("listed", "/srv/app/.worktrees/fix", None),
            chat("neighbor", "/srv/apple", None),
        ];
        let want = [
            ("listed", "other"),
            ("one", "main"),
            ("three", "other"),
            ("two", "fix"),
        ];
        assert_eq!(tags(&project, &chats), pairs(&want));
        let two = &worktree_tags(&project, &chats)["two"];
        assert_eq!(two.folder, "/srv/app/.worktrees/fix");
    }

    #[test]
    fn one_place_or_a_plain_folder_needs_no_tags() {
        let lanes = serde_json::json!([{ "groups": [
            { "id": "a", "label": "main", "path": "/srv/app" },
            { "id": "b", "label": "fix", "path": "/srv/fix" },
            { "id": "c", "label": "notes", "path": "/srv/notes", "isGit": false },
        ]}]);
        let project = project(lanes);
        let same = [
            chat("one", "/srv/app", None),
            chat("two", "/srv/app/src", None),
        ];
        assert!(tags(&project, &same).is_empty());
        let folder = [
            chat("one", "/srv/app", None),
            chat("two", "/srv/notes", None),
        ];
        assert!(tags(&project, &folder).is_empty());
    }

    #[test]
    fn kanban_tasks_share_one_tag_and_named_worktrees_do_not() {
        let project = project(serde_json::json!([{ "groups": [
            { "id": "a", "label": "main", "path": "/srv/app" },
            { "id": "k", "label": "kanban", "path": "/srv/app/.worktrees", "isKanban": true },
        ]}]));
        let chats = [
            chat("task", "/srv/app/.worktrees/t_0af3", None),
            chat("named", "/srv/app/.worktrees/t_fix", None),
        ];
        let want = [("named", "main"), ("task", "kanban")];
        assert_eq!(tags(&project, &chats), pairs(&want));
    }
}
