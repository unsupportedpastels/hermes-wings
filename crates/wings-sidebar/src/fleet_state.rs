//! What the sidebar remembers about other machines, and the actions their rows emit.
//!
//! Everything is keyed by machine, or by the machine-and-agent key of
//! [`encode_fleet_agent_target`](crate::model::encode_fleet_agent_target), so one agent or chat
//! id on two machines never mixes.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use gpui::{Pixels, Point};

use crate::context_menu::{context_submenu, gateway_menu};
use crate::model::{ChatRowModel, ProjectRowModel, SidebarState, decode_fleet_agent_target};

/// Chats of one agent on another machine.
#[derive(Clone, Debug, PartialEq)]
pub enum RemoteChats {
    Loading,
    Failed,
    Loaded(Vec<ChatRowModel>),
}

/// Projects of one agent on another machine, read when a chat is about to be moved.
#[derive(Clone, Debug, PartialEq)]
pub enum RemoteProjects {
    Loading,
    Failed,
    Loaded(Vec<ProjectRowModel>),
}

/// What a chat's menu asks for beyond pinning and archiving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatOp {
    OpenTab,
    OpenWindow,
    Rename,
    Delete,
    ToggleUnread,
    Unarchive,
    Branch,
    Export,
    /// Files the chat in a project, or takes it out of one.
    Move(Option<String>),
}

/// Other machines' disclosure, chats and status notes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FleetView {
    /// Folded machines.
    pub closed: HashSet<String>,
    /// Agents whose chats are listed, by machine-and-agent key.
    pub open_agents: HashSet<String>,
    /// Loaded chats, by machine-and-agent key.
    pub chats: HashMap<String, RemoteChats>,
    /// Projects a chat can move to, by machine-and-agent key.
    pub projects: HashMap<String, RemoteProjects>,
    /// Agents showing all their chats.
    pub all_chats: HashSet<String>,
    /// Why a machine is not connected.
    pub notes: HashMap<String, String>,
    /// Host of each machine.
    pub addresses: HashMap<String, String>,
    /// Machine order the user chose.
    pub order: Vec<String>,
    /// The machine this window is connected to.
    pub own: OwnMachine,
    /// Simple mode: what only advanced users need is left out.
    pub simple: bool,
    /// Machines that refuse this app until the user signs in.
    pub needs_sign_in: HashSet<String>,
    /// Machines whose sign-in is open in the browser.
    pub signing_in: HashSet<String>,
    /// Machines being checked again.
    pub checking: HashSet<String>,
    /// Chat whose menu is open, as `(agent key, chat id)`.
    pub menu_chat: Option<(String, String)>,
    /// Agents whose chats are being read, so each has one read in flight.
    pub loading: HashSet<String>,
    /// When each agent's chats were last read.
    pub loaded_at: HashMap<String, Instant>,
    /// Machine whose new-agent page opens once the window reaches it.
    pub pending: Option<String>,
    /// Set by a fold or move until the app has saved it.
    pub dirty: bool,
}

/// The connected machine, as its menu shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnMachine {
    pub id: String,
    pub address: String,
    /// Whether a model can answer; `None` until the machine has said.
    pub inference: Option<Inference>,
    pub restarting: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inference {
    pub ready: bool,
    /// Why not.
    pub reason: Option<String>,
}

/// Sidebar requests about another machine.
#[derive(Clone, Debug, PartialEq)]
pub enum FleetAction {
    ToggleMachine(String),
    OpenMenu {
        connection_id: String,
        anchor: Point<Pixels>,
    },
    /// Shows or hides an agent's chats.
    ToggleAgent(String),
    ShowAllChats(String),
    RetryChats(String),
    OpenChat {
        agent: String,
        session: String,
    },
    OpenChatMenu {
        agent: String,
        session: String,
        anchor: Point<Pixels>,
    },
    PinChat {
        agent: String,
        session: String,
        pinned: bool,
    },
    /// Pins the chat, or unpins it when it is pinned.
    TogglePin {
        agent: String,
        session: String,
    },
    ArchiveChat {
        agent: String,
        session: String,
    },
    /// Runs `op` on a chat of machine-and-agent `agent`.
    Chat {
        agent: String,
        session: String,
        op: ChatOp,
    },
    CheckAgain(String),
    /// Connects this window to the machine.
    Switch(String),
    /// Connects to the machine and starts a new agent there.
    NewAgent(String),
    Move {
        connection_id: String,
        up: bool,
    },
    /// Signs in to the machine in the browser, or stops doing so.
    SignIn(String),
    CopyAddress(String),
    /// Restarts this window's own machine, after a question.
    Restart,
    MachineSettings,
    /// Connects this window to its own machine again.
    Reconnect,
    /// Opens the machine's system page, at its logs for `logs`.
    OpenSystem {
        logs: bool,
    },
}

impl FleetView {
    pub fn is_open(&self, connection_id: &str) -> bool {
        !self.closed.contains(connection_id)
    }

    /// Folded machines cost nothing: whether `connection_id` may be contacted.
    pub fn agent_open(&self, key: &str) -> bool {
        self.open_agents.contains(key)
            && decode_fleet_agent_target(key).is_some_and(|(machine, _)| self.is_open(machine))
    }

    /// Chat `session` of agent `key`.
    pub fn chat_mut(&mut self, key: &str, session: &str) -> Option<&mut ChatRowModel> {
        match self.chats.get_mut(key)? {
            RemoteChats::Loaded(rows) => rows.iter_mut().find(|r| r.id == session),
            _ => None,
        }
    }

    /// Chat `session` of agent `key`, when its chats are listed.
    pub fn chat(&self, key: &str, session: &str) -> Option<&ChatRowModel> {
        match self.chats.get(key)? {
            RemoteChats::Loaded(rows) => rows.iter().find(|r| r.id == session),
            _ => None,
        }
    }

    /// Takes a deleted chat out of the list.
    pub fn remove_chat(&mut self, key: &str, session: &str) {
        if let Some(RemoteChats::Loaded(rows)) = self.chats.get_mut(key) {
            rows.retain(|r| r.id != session);
        }
    }

    /// Drops everything about machines not in `known`.
    pub fn retain_machines(&mut self, known: &HashSet<&str>) {
        let owned = |key: &String| {
            decode_fleet_agent_target(key).is_some_and(|(machine, _)| known.contains(machine))
        };
        self.open_agents.retain(owned);
        self.all_chats.retain(owned);
        self.chats.retain(|key, _| owned(key));
        self.projects.retain(|key, _| owned(key));
        self.checking.retain(|m| known.contains(m.as_str()));
    }
}

fn toggle(set: &mut HashSet<String>, item: String) {
    if !set.remove(&item) {
        set.insert(item);
    }
}

/// Applies the part of `action` that only changes what the sidebar shows.
pub(crate) fn apply(state: &mut SidebarState, action: FleetAction) -> bool {
    match action {
        FleetAction::ToggleMachine(machine) => {
            toggle(&mut state.fleet.closed, machine);
            state.fleet.dirty = true;
            state.dismiss_menus();
            true
        }
        FleetAction::OpenMenu {
            connection_id,
            anchor,
        } => {
            state.fleet.menu_chat = None;
            gateway_menu::open(state, Some(connection_id), anchor)
        }
        FleetAction::OpenChatMenu {
            agent,
            session,
            anchor,
        } => {
            let row = state.fleet.chat(&agent, &session);
            let (pinned, archived) = row.map_or((false, false), |r| (r.pinned, r.archived));
            let changed =
                context_submenu::open_context_menu(state, session.clone(), pinned, anchor);
            if let Some(menu) = state.context_menu.as_mut() {
                menu.archived = archived;
            }
            state.fleet.menu_chat = Some((agent, session));
            changed
        }
        FleetAction::ToggleAgent(key) => {
            toggle(&mut state.fleet.open_agents, key);
            state.dismiss_menus();
            true
        }
        FleetAction::ShowAllChats(key) => {
            toggle(&mut state.fleet.all_chats, key);
            true
        }
        FleetAction::Move { connection_id, up } => {
            let shown = machine_order(state);
            state.dismiss_menus();
            if let Some(next) = crate::sidebar_order::nudged(&shown, &connection_id, up) {
                state.fleet.order = crate::sidebar_order::merge_visible(&state.fleet.order, &next);
                state.fleet.dirty = true;
                sort_groups(state);
            }
            true
        }
        _ => state.dismiss_menus(),
    }
}

/// How many other machines are listed above the connected one.
pub(crate) fn above_own(state: &SidebarState) -> usize {
    let order = &state.fleet.order;
    let rank = |id: &str| order.iter().position(|o| o == id);
    // Until it has been moved, the connected machine comes first.
    let Some(own) = rank(&state.fleet.own.id) else {
        return 0;
    };
    let above =
        |g: &&crate::model::FleetMachineGroup| rank(&g.connection_id).is_some_and(|r| r < own);
    state.fleet_groups.iter().take_while(above).count()
}

/// Every listed machine, the connected one included, from top to bottom.
pub(crate) fn machine_order(state: &SidebarState) -> Vec<String> {
    let ids = state.fleet_groups.iter().map(|g| g.connection_id.clone());
    let mut shown: Vec<String> = ids.collect();
    if !state.fleet.own.id.is_empty() {
        shown.insert(above_own(state), state.fleet.own.id.clone());
    }
    shown
}

/// Puts the machines in the user's order.
pub fn sort_groups(state: &mut SidebarState) {
    let order = &state.fleet.order;
    let rank = |id: &str| order.iter().position(|o| o == id).unwrap_or(usize::MAX);
    state
        .fleet_groups
        .sort_by_key(|group| rank(&group.connection_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FleetMachineGroup, encode_fleet_agent_target};

    fn machines(ids: &[&str]) -> SidebarState {
        SidebarState {
            fleet_groups: ids
                .iter()
                .map(|id| FleetMachineGroup {
                    connection_id: (*id).to_owned(),
                    ..FleetMachineGroup::default()
                })
                .collect(),
            ..SidebarState::default()
        }
    }

    #[test]
    fn one_agent_name_on_two_machines_opens_separately() {
        let mut state = machines(&["lab", "nas"]);
        let lab = encode_fleet_agent_target("lab", "default");
        let nas = encode_fleet_agent_target("nas", "default");
        apply(&mut state, FleetAction::ToggleAgent(lab.clone()));
        assert!(state.fleet.agent_open(&lab) && !state.fleet.agent_open(&nas));

        // A folded machine is not contacted, whatever was open in it.
        apply(&mut state, FleetAction::ToggleMachine("lab".into()));
        assert!(!state.fleet.agent_open(&lab));
        assert!(state.fleet.dirty);

        state.fleet.retain_machines(&HashSet::from(["nas"]));
        assert!(state.fleet.open_agents.is_empty());
    }

    #[test]
    fn moving_a_machine_survives_a_new_roster() {
        let mut state = machines(&["lab", "nas", "vps"]);
        let action = FleetAction::Move {
            connection_id: "vps".into(),
            up: true,
        };
        apply(&mut state, action);
        let shown = |s: &SidebarState| {
            let ids = s.fleet_groups.iter().map(|g| g.connection_id.clone());
            ids.collect::<Vec<_>>()
        };
        assert_eq!(shown(&state), ["lab", "vps", "nas"]);
        state.fleet_groups = machines(&["lab", "nas", "vps"]).fleet_groups;
        sort_groups(&mut state);
        assert_eq!(shown(&state), ["lab", "vps", "nas"]);
    }

    #[test]
    fn dismissing_closes_a_chat_menu_and_a_machine_menu_replaces_it() {
        let mut state = machines(&["lab"]);
        let anchor = Point::default();
        let agent = encode_fleet_agent_target("lab", "default");
        apply(
            &mut state,
            FleetAction::OpenChatMenu {
                agent,
                session: "s".into(),
                anchor,
            },
        );
        assert!(state.context_menu.is_some() && state.fleet.menu_chat.is_some());
        let connection_id = "lab".to_owned();
        apply(
            &mut state,
            FleetAction::OpenMenu {
                connection_id,
                anchor,
            },
        );
        assert!(state.gateway_menu.is_some() && state.fleet.menu_chat.is_none());
        assert!(state.dismiss_menus() && state.gateway_menu.is_none());
    }
}
