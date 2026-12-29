//! Project folder rows and the owner-scoped actions their row, menu and drag emit.

use crate::model::{AgentCardModel, BranchClusterModel, ChatRowModel};
use wings_protocol::sidebar_model::ActiveProjectSummary;

/// Agent (and machine) a project belongs to. Project ids are only unique per agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProjectOwner {
    /// Owning machine, or `None` for the connected one.
    pub connection_id: Option<String>,
    pub profile: String,
}

/// One project of one agent. `owner` is `None` only for rows built without one (fixtures).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProjectTarget {
    pub owner: Option<ProjectOwner>,
    pub id: String,
}

/// Everything a project row, its menu, or an agent menu can ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectAction {
    /// Opens the create dialog for an agent, optionally filing `move_session` into the result.
    OpenCreate {
        owner: ProjectOwner,
        move_session: Option<String>,
    },
    /// Starts a chat in the project, in its own tab.
    NewChat(ProjectTarget),
    Reveal(ProjectTarget),
    CopyPath(ProjectTarget),
    AddFolder(ProjectTarget),
    /// `Some(None)` clears a field, `None` leaves it alone.
    SetAppearance {
        target: ProjectTarget,
        color: Option<Option<String>>,
        icon: Option<Option<String>>,
    },
    SetActive {
        target: ProjectTarget,
        active: bool,
    },
    Rename {
        target: ProjectTarget,
        name: String,
    },
    Delete(ProjectTarget),
    /// Asks which agents see the project.
    Share(ProjectTarget),
    /// Takes this agent off a project other agents keep.
    Unshare(ProjectTarget),
    /// Moves the project one place up (`up`) or down among its agent's projects.
    Nudge {
        target: ProjectTarget,
        up: bool,
    },
    /// Drops the project on `onto`, another project of the same agent.
    Reorder {
        target: ProjectTarget,
        onto: String,
    },
}

/// Where a project row stands, and what its menu may offer there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectPlace {
    /// Whether the project can move up and down.
    pub(crate) moves: (bool, bool),
    /// New chats start in this project.
    pub(crate) active: bool,
    /// The machine shares projects and has another agent to share with.
    pub(crate) shareable: bool,
    /// Name of the agent that lists the project.
    pub(crate) agent: String,
    /// Names of every agent that sees it, when there are several.
    pub(crate) shared_with: Vec<String>,
}

impl ProjectPlace {
    /// Fills in what depends on the agents of the machine.
    pub(crate) fn among(mut self, project: &ProjectRowModel, agents: &[AgentCardModel]) -> Self {
        let name = |profile: &str| {
            let known = agents
                .iter()
                .find(|a| a.profile.eq_ignore_ascii_case(profile));
            known.map_or_else(|| profile.to_owned(), |a| a.display_name.clone())
        };
        // A machine that cannot share names no agents at all.
        self.shareable = !project.agents.is_empty() && agents.len() > 1;
        if let Some(owner) = &project.owner {
            self.agent = name(&owner.profile);
        }
        if project.is_shared() {
            self.shared_with = project.agents.iter().map(|a| name(a)).collect();
        }
        self
    }
}

/// Collapsible project folder row inside the `Projects` section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectRowModel {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub count: usize,
    /// The machine did not say how many chats there are, so `count` holds only the listed ones.
    pub uncounted: bool,
    /// The project's own chats were not read yet: what is listed may be only a part.
    pub unread: bool,
    pub expanded: bool,
    pub sessions: Vec<ChatRowModel>,
    /// Optional nested branch clusters rendered instead of flat [`Self::sessions`] when non-empty.
    pub clusters: Vec<BranchClusterModel>,
    pub owner: Option<ProjectOwner>,
    /// Primary folder, when the project has one.
    pub path: Option<String>,
    /// Agents sharing the project; more than one means it is shared.
    pub agents: Vec<String>,
}

impl ProjectRowModel {
    /// Builds a project row from a protocol [`ActiveProjectSummary`].
    pub fn from_summary(
        summary: &ActiveProjectSummary,
        expanded: bool,
        sessions: Vec<ChatRowModel>,
    ) -> Self {
        let p = &summary.project;
        let text = |v: &Option<String>| {
            let t = v.as_deref().map(str::trim).filter(|s| !s.is_empty());
            t.map(str::to_owned)
        };
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            icon: p.icon.clone(),
            color: p.color.clone(),
            count: summary.visible_count,
            uncounted: p.session_count.is_none(),
            unread: false,
            expanded,
            sessions,
            clusters: Vec::new(),
            owner: text(&p.profile).map(|profile| ProjectOwner {
                connection_id: text(&p.connection_id),
                profile,
            }),
            path: text(&p.primary_path),
            agents: p
                .agents
                .clone()
                .map(|mut a| {
                    if a.is_empty()
                        && let Some(profile) = text(&p.profile)
                    {
                        a.push(profile);
                    }
                    a
                })
                .unwrap_or_default(),
        }
    }

    /// Attaches grouped [`BranchClusterModel`] entries to this project row.
    pub fn with_clusters(mut self, clusters: Vec<BranchClusterModel>) -> Self {
        self.clusters = clusters;
        self
    }

    /// The number to show, or `None` while it would be wrong.
    pub fn shown_count(&self) -> Option<usize> {
        (!(self.unread && self.uncounted)).then_some(self.count)
    }

    /// Notes whether the project's chats were `read`. One without any chats needs no reading.
    pub fn mark_read(&mut self, read: bool) {
        self.unread = !read && (self.uncounted || self.count > 0);
    }

    /// Visits every listed chat of the project.
    pub fn each_chat(&mut self, visit: impl Fn(&mut ChatRowModel)) {
        self.sessions.iter_mut().for_each(&visit);
        for cluster in &mut self.clusters {
            visit(&mut cluster.parent);
            cluster.children.iter_mut().for_each(&visit);
        }
    }

    fn listed(&self) -> usize {
        let branches = self.clusters.iter().map(|c| 1 + c.children.len());
        self.sessions.len() + branches.sum::<usize>()
    }

    /// Whether the open project still waits for chats that are not listed.
    pub(crate) fn is_incomplete(&self) -> bool {
        self.unread && self.shown_count().is_none_or(|n| n > self.listed())
    }

    /// Copy of the row's own fields, without cloning its chats.
    pub(crate) fn without_chats(&self) -> Self {
        Self {
            id: self.id.clone(),
            name: self.name.clone(),
            icon: self.icon.clone(),
            color: self.color.clone(),
            count: self.count,
            uncounted: self.uncounted,
            unread: self.unread,
            expanded: self.expanded,
            sessions: Vec::new(),
            clusters: Vec::new(),
            owner: self.owner.clone(),
            path: self.path.clone(),
            agents: self.agents.clone(),
        }
    }

    pub fn target(&self) -> ProjectTarget {
        ProjectTarget {
            owner: self.owner.clone(),
            id: self.id.clone(),
        }
    }

    pub(crate) const fn is_shared(&self) -> bool {
        self.agents.len() > 1
    }

    /// Key naming this row's open menu, distinct for the same id under two agents.
    pub(crate) fn menu_key(&self) -> String {
        self.owner.as_ref().map_or_else(
            || self.id.clone(),
            |o| {
                let machine = o.connection_id.as_deref().unwrap_or_default();
                format!("{machine}\x1f{}\x1f{}", o.profile, self.id)
            },
        )
    }
}

/// Splits the project id back out of a [`ProjectRowModel::menu_key`].
pub(crate) fn menu_key_id(key: &str) -> &str {
    key.rsplit_once('\x1f').map_or(key, |(_, id)| id)
}
