//! Other machines in the sidebar: which are listed, their agents' chats, and their actions.
//!
//! A folded or offline machine is never contacted. An agent's chats are read when it is opened,
//! then again only when it is reopened a minute later or on Retry.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Context, Window};
use wings_i18n::generated::strings as s;
use wings_protocol::api::Connection;
use wings_protocol::core::Phase;
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::fleet_roster::{FleetRoster, RosterSourceInput, build_fleet_roster};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_shell::model::{ToastItem, ToastTone as Tone};
use wings_sidebar::fleet_state::{ChatOp, FleetAction, FleetView, RemoteChats, sort_groups};
use wings_sidebar::model::{
    ChatRowModel, FleetMachineGroup, HostConnectionState, SessionDotState, SidebarAction,
    SidebarState, decode_fleet_agent_target, encode_fleet_agent_target,
};

use super::{prepare_fleet_connection, select_fleet_agent};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_project::live_sidebar_hydrate::row_work::hydrate_arrived;
use crate::live_rest::{
    SessionMutationError, patch_session_field, set_session_archived, toggle_pin_session,
};
use crate::upstream::connection_store::{SavedConnection, load_token_in};
use crate::workspace::WingsWorkspace;
use crate::{machine_menu, remote_chats, remote_tabs};

type C<'a> = Context<'a, WingsWorkspace>;

/// Reopening an agent within this time shows what was read before.
const CHATS_FRESH: Duration = Duration::from_secs(60);
const CMD_UNDO_ARCHIVE: &str = "cmd:undo-fleet-archive:";

/// Adds the machines without agents, their notes and the user's order to `groups`.
/// Returns whether anything outside `groups` changed.
pub(crate) fn project(
    sidebar: &mut SidebarState,
    roster: Option<&FleetRoster>,
    active: &str,
    groups: &mut Vec<FleetMachineGroup>,
) -> bool {
    let seen = |fleet: &FleetView| {
        (
            fleet.notes.clone(),
            fleet.checking.clone(),
            fleet.needs_sign_in.clone(),
        )
    };
    let before = seen(&sidebar.fleet);
    active.clone_into(&mut sidebar.fleet.own.id);
    sidebar.fleet.needs_sign_in.clear();
    sidebar.fleet.notes.clear();
    sidebar.fleet.checking.clear();
    let mut installs: HashSet<&str> = HashSet::new();
    for source in roster.map_or(&[][..], |r| &r.sources) {
        let id = source.connection_id.trim();
        let install = source.install_id.as_deref().filter(|i| !i.is_empty());
        let repeated = install.is_some_and(|i| !installs.insert(i));
        if id.is_empty() || id == active {
            continue;
        }
        if let Some(note) = source.error.as_deref().filter(|_| !source.reachable) {
            sidebar.fleet.notes.insert(id.to_owned(), note.to_owned());
        }
        if source.needs_sign_in {
            sidebar.fleet.needs_sign_in.insert(id.to_owned());
        }
        // The same gateway saved twice is one machine.
        if repeated || groups.iter().any(|g| g.connection_id == id) {
            continue;
        }
        let label = Some(source.label.trim()).filter(|l| !l.is_empty());
        groups.push(FleetMachineGroup {
            connection_id: id.to_owned(),
            label: label.unwrap_or(id).to_owned(),
            status: if source.reachable {
                HostConnectionState::Connected
            } else {
                HostConnectionState::Disconnected
            },
            deferred: source.deferred,
            agents: Vec::new(),
        });
    }
    let known: HashSet<&str> = groups.iter().map(|g| g.connection_id.as_str()).collect();
    sidebar.fleet.retain_machines(&known);
    std::mem::swap(&mut sidebar.fleet_groups, groups);
    sort_groups(sidebar);
    std::mem::swap(&mut sidebar.fleet_groups, groups);
    before != seen(&sidebar.fleet)
}

/// Sets the folded machines aside and returns the ones to probe.
pub(crate) fn split_folded(
    ws: &mut WingsWorkspace,
    saved: Vec<SavedConnection>,
) -> Vec<SavedConnection> {
    let active = ws.workspace.connection_id.trim();
    let (probed, folded) = saved.into_iter().partition(|e| {
        let id = e.id.trim();
        id == active || ws.workspace.sidebar.fleet.is_open(id)
    });
    ws.live.projects_rpc.folded_machines = folded;
    probed
}

/// Lists the folded machines as they were last seen.
pub(crate) fn keep_folded(ws: &WingsWorkspace, mut next: FleetRoster) -> FleetRoster {
    let previous = ws.live.cached_fleet_roster.as_ref();
    for entry in &ws.live.projects_rpc.folded_machines {
        let id = entry.id.trim();
        if id.is_empty() || next.sources.iter().any(|s| s.connection_id == id) {
            continue;
        }
        let known = previous.filter(|p| p.sources.iter().any(|s| s.connection_id == id));
        let unseen;
        let from = match known {
            Some(roster) => roster,
            None => {
                let label = Some(entry.label.trim()).filter(|l| !l.is_empty());
                let input = RosterSourceInput {
                    connection_id: id.to_owned(),
                    connection_kind: entry.kind.clone(),
                    connection_label: label.unwrap_or(id).to_owned(),
                    deferred: true,
                    ..Default::default()
                };
                unseen = build_fleet_roster(&[input], id);
                &unseen
            }
        };
        let own = |c: &str| c == id;
        next.sources.extend(
            from.sources
                .iter()
                .filter(|s| own(&s.connection_id))
                .cloned(),
        );
        next.agents.extend(
            from.agents
                .iter()
                .filter(|a| own(&a.connection_id))
                .cloned(),
        );
    }
    next
}

/// Handles `action`. The sidebar's own state changes first.
pub(crate) fn dispatch(
    ws: &mut WingsWorkspace,
    action: FleetAction,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    ws.workspace
        .sidebar
        .apply(SidebarAction::Fleet(action.clone()));
    crate::sidebar_order_glue::flush(ws, None);
    cx.notify();
    match action {
        FleetAction::ToggleMachine(id) => {
            if !ws.workspace.sidebar.fleet.is_open(&id) {
                return;
            }
            let unseen = group(ws, &id).is_none_or(|g| g.deferred);
            crate::live_client::fleet_roster_fetch::refresh_fleet_roster_if_stale(
                ws, w, cx, unseen,
            );
            let open: Vec<String> = ws
                .workspace
                .sidebar
                .fleet
                .open_agents
                .iter()
                .filter(|key| decode_fleet_agent_target(key).is_some_and(|(m, _)| m == id))
                .cloned()
                .collect();
            for key in open {
                load_chats(ws, &key, false, cx);
            }
        }
        FleetAction::ToggleAgent(key) => {
            if ws.workspace.sidebar.fleet.agent_open(&key) {
                load_chats(ws, &key, false, cx);
            }
        }
        FleetAction::RetryChats(key) => load_chats(ws, &key, true, cx),
        FleetAction::OpenChat { agent, session } => {
            remote_tabs::open(ws, &agent, session, remote_tabs::Place::Here, w, cx);
        }
        FleetAction::OpenChatMenu { agent, session, .. } => {
            ws.workspace.sidebar.menu_chat_open = remote_tabs::is_open(&agent, &session, cx);
            remote_chats::show_projects(ws, &agent);
        }
        FleetAction::Chat { agent, session, op } => match op {
            ChatOp::ToggleUnread => {
                let row = ws.workspace.sidebar.fleet.chat(&agent, &session);
                let unread = row.is_some_and(|r| r.unread);
                change_chat(ws, agent, session, Change::Unread(!unread), false, cx);
            }
            ChatOp::Unarchive => {
                change_chat(ws, agent, session, Change::Archive(false), false, cx);
            }
            op => remote_chats::run(ws, &agent, session, op, w, cx),
        },
        FleetAction::TogglePin { agent, session } => {
            let row = ws.workspace.sidebar.fleet.chat(&agent, &session);
            let pinned = row.is_some_and(|r| r.pinned);
            change_chat(ws, agent, session, Change::Pin(!pinned), true, cx);
        }
        FleetAction::Switch(id) => select_fleet_agent(ws, &id, "", w, cx),
        FleetAction::NewAgent(id) => go_to(ws, &id, w, cx),
        FleetAction::CheckAgain(id) => {
            ws.workspace.sidebar.fleet.checking.insert(id);
            crate::live_client::fleet_roster_fetch::refresh_fleet_roster_if_stale(ws, w, cx, true);
            if !ws.live.fleet_roster_in_flight {
                ws.workspace.sidebar.fleet.checking.clear();
            }
        }
        FleetAction::MachineSettings => ws.open_gateway_settings_page(w, cx),
        FleetAction::Reconnect => ws.reconnect_saved(w, cx),
        FleetAction::OpenSystem { logs } => {
            let route = if logs {
                "/settings?tab=system#logs"
            } else {
                "/settings?tab=system"
            };
            ws.open_settings_route(route, w, cx);
        }
        FleetAction::PinChat {
            agent,
            session,
            pinned,
        } => change_chat(ws, agent, session, Change::Pin(pinned), true, cx),
        FleetAction::ArchiveChat { agent, session } => {
            change_chat(ws, agent, session, Change::Archive(true), true, cx);
        }
        FleetAction::OpenMenu { connection_id, .. } => {
            machine_menu::describe(ws, Some(&connection_id), cx);
        }
        FleetAction::SignIn(id) => machine_menu::sign_in(ws, &id, w, cx),
        FleetAction::Restart => machine_menu::ask_restart(ws, w, cx),
        FleetAction::CopyAddress(address) => {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(address.clone()));
            ws.toast(s::COMMON_COPIED, Some(address), Tone::Success, cx);
        }
        FleetAction::ShowAllChats(_) | FleetAction::Move { .. } => {}
    }
}

fn group<'a>(ws: &'a WingsWorkspace, id: &str) -> Option<&'a FleetMachineGroup> {
    let mut groups = ws.workspace.sidebar.fleet_groups.iter();
    groups.find(|g| g.connection_id == id)
}

/// Connects to `machine`, then opens its new-agent page.
fn go_to(ws: &mut WingsWorkspace, machine: &str, w: &mut Window, cx: &mut C<'_>) {
    select_fleet_agent(ws, machine, "", w, cx);
    if ws.workspace.connection_id == machine {
        ws.workspace.sidebar.fleet.pending = Some(machine.to_owned());
    }
}

/// Opens what [`go_to`] left waiting. Returns whether it did, and so synced the window.
pub(crate) fn finish_pending(ws: &mut WingsWorkspace, w: &mut Window, cx: &mut C<'_>) -> bool {
    let Some(machine) = ws.workspace.sidebar.fleet.pending.clone() else {
        return false;
    };
    if !cx.has_global::<Pcg>() || cx.global::<Pcg>().0.home_phase() != Phase::Online {
        return false;
    }
    if machine != ws.workspace.connection_id {
        ws.workspace.sidebar.fleet.pending = None;
        return false;
    }
    if ws.live.pending_fleet_profile.is_some() {
        return false;
    }
    ws.workspace.sidebar.fleet.pending = None;
    ws.handle_sidebar_action(SidebarAction::NewAgent, w, cx);
    true
}

/// Finds how to reach the machine and profile of `key`. Reads no secret.
pub(crate) fn route(
    ws: &WingsWorkspace,
    key: &str,
) -> Option<(SavedConnection, String, Option<PathBuf>)> {
    let (machine, profile) = decode_fleet_agent_target(key)?;
    let (entry, dir) = crate::ssh_machine::saved(ws.secondary.upstream(), machine);
    Some((entry?, profile.to_owned(), dir))
}

/// How to reach `profile` on the machine of `entry`. Reads its token; never call it while drawing.
pub(crate) fn account_for(
    entry: &SavedConnection,
    profile: &str,
    dir: Option<&Path>,
) -> Result<Connection, String> {
    let prepared = prepare_fleet_connection(Some(entry), &entry.id, profile, |url, oauth| {
        if os_keychain_denied() {
            String::new()
        } else {
            load_token_in(dir, url, oauth).unwrap_or_default()
        }
    });
    let connection: Connection = prepared?.0;
    wings_protocol::ssh_remote::ready_blocking(&connection.url)?;
    // The chats' own requests find the machine by this key.
    let key = encode_fleet_agent_target(entry.id.trim(), profile);
    wings_protocol::remote_owner::register(&key, &connection);
    Ok(connection)
}

pub(crate) fn client_for(
    entry: &SavedConnection,
    profile: &str,
    dir: Option<&Path>,
) -> Result<HttpProxyClient, String> {
    let connection = account_for(entry, profile, dir)?;
    HttpProxyClient::new(connection).map_err(|_| s::ERRORS_GENERIC_FAILURE.to_owned())
}

/// Whether opening an agent of `machine` reads its chats. A machine over SSH is never contacted on
/// its own; opening one of its agents is the ask.
fn may_read(ws: &WingsWorkspace, machine: &str, entry: Option<&SavedConnection>) -> bool {
    entry.is_some_and(|e| wings_protocol::ssh_remote::is_ssh(&e.url))
        || group(ws, machine)
            .is_some_and(|g| g.status == HostConnectionState::Connected && !g.deferred)
}

pub(crate) fn load_chats(ws: &mut WingsWorkspace, key: &str, force: bool, cx: &mut C<'_>) {
    let Some((machine, _)) = decode_fleet_agent_target(key) else {
        return;
    };
    let route = route(ws, key);
    let reachable = may_read(ws, machine, route.as_ref().map(|(entry, ..)| entry));
    let fleet = &mut ws.workspace.sidebar.fleet;
    let fresh = fleet
        .loaded_at
        .get(key)
        .is_some_and(|at| at.elapsed() < CHATS_FRESH);
    if fleet.loading.contains(key) || (fresh && !force) {
        return;
    }
    let Some((entry, profile, dir)) = route.filter(|_| reachable || force) else {
        let missing = || RemoteChats::Failed;
        fleet.chats.entry(key.to_owned()).or_insert_with(missing);
        return;
    };
    if !matches!(fleet.chats.get(key), Some(RemoteChats::Loaded(_))) {
        fleet.chats.insert(key.to_owned(), RemoteChats::Loading);
    }
    fleet.loading.insert(key.to_owned());
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("wings-fleet-chats".into())
        .spawn(move || {
            let read = client_for(&entry, &profile, dir.as_deref()).and_then(|http| {
                let value = crate::live_rest::fetch_sessions_snapshot(&http, &profile)?;
                Ok(rows(&value, &entry.id, &profile))
            });
            let _ = tx.send_blocking(read);
        });
    let key = key.to_owned();
    if spawned.is_err() {
        fleet.loading.remove(&key);
        fleet.chats.insert(key, RemoteChats::Failed);
        return;
    }
    cx.spawn(async move |weak, cx| {
        let read = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let _ = weak.update(cx, |ws, cx| {
            let fleet = &mut ws.workspace.sidebar.fleet;
            if !fleet.loading.remove(&key) {
                return;
            }
            match read {
                Ok(rows) => {
                    fleet.loaded_at.insert(key.clone(), Instant::now());
                    fleet.chats.insert(key.clone(), RemoteChats::Loaded(rows));
                    hydrate_arrived(&mut ws.workspace, cx);
                    if decode_fleet_agent_target(&key)
                        .and_then(|(machine, _)| group(ws, machine))
                        .is_some_and(|g| g.agents.len() > 1)
                        && ws.workspace.sidebar.fleet.agent_open(&key)
                    {
                        remote_chats::load_projects(ws, &key, cx);
                    }
                }
                // Chats that were already listed stay.
                Err(_) if matches!(fleet.chats.get(&key), Some(RemoteChats::Loaded(_))) => {}
                Err(_) => {
                    fleet.chats.insert(key, RemoteChats::Failed);
                }
            }
            cx.notify();
        });
    })
    .detach();
}

fn rows(value: &serde_json::Value, machine: &str, profile: &str) -> Vec<ChatRowModel> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let (pinned, sessions) =
        crate::live_project::subagent_sidebar_sync::parse_sessions_snapshot(value);
    sessions
        .iter()
        .map(|session| {
            let mut row = crate::fixture_parse::row_from_session(session, &HashMap::new(), now);
            row.pinned = pinned.contains(&row.id);
            row.connection_id = Some(machine.to_owned());
            row.profile = Some(profile.to_owned());
            row
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Change {
    Pin(bool),
    Archive(bool),
    Unread(bool),
}

impl Change {
    /// Applies the change and returns the one that takes it back.
    fn apply(self, row: &mut ChatRowModel) -> Self {
        match self {
            Self::Pin(on) => Self::Pin(std::mem::replace(&mut row.pinned, on)),
            Self::Archive(on) => Self::Archive(std::mem::replace(&mut row.archived, on)),
            Self::Unread(on) => {
                row.dot_state = if on {
                    SessionDotState::Unread
                } else {
                    SessionDotState::Idle
                };
                Self::Unread(std::mem::replace(&mut row.unread, on))
            }
        }
    }

    fn send(self, http: &HttpProxyClient, profile: &str, id: &str) -> Result<(), ()> {
        match self {
            Self::Pin(on) => toggle_pin_session(http, profile, id, on)
                .map(|_| ())
                .map_err(|_| ()),
            Self::Archive(on) => {
                set_session_archived(http, profile, id, on).map_err(|_: SessionMutationError| ())
            }
            Self::Unread(on) => {
                let field = ("unread", serde_json::Value::Bool(on));
                patch_session_field(http, profile, id, "read state", field).map_err(|_| ())
            }
        }
    }
}

/// Changes a chat on the machine that owns it: shown at once, taken back if that fails.
fn change_chat(
    ws: &mut WingsWorkspace,
    key: String,
    id: String,
    change: Change,
    announce: bool,
    cx: &mut C<'_>,
) {
    let route = route(ws, &key);
    let Some(row) = ws.workspace.sidebar.fleet.chat_mut(&key, &id) else {
        return;
    };
    let back = change.apply(row);
    let Some((entry, profile, dir)) = route else {
        return failed(ws, &key, &id, back, cx);
    };
    let (tx, rx) = async_channel::bounded(1);
    let sent = id.clone();
    let spawned = std::thread::Builder::new()
        .name("wings-fleet-chat".into())
        .spawn(move || {
            let done = client_for(&entry, &profile, dir.as_deref())
                .map_err(|_| ())
                .and_then(|http| change.send(&http, &profile, &sent));
            let _ = tx.send_blocking(done);
        });
    if spawned.is_err() {
        return failed(ws, &key, &id, back, cx);
    }
    cx.spawn(async move |weak, cx| {
        let done = rx.recv().await.unwrap_or(Err(()));
        let _ = weak.update(cx, |ws, cx| {
            if done.is_err() {
                return failed(ws, &key, &id, back, cx);
            }
            if announce && matches!(change, Change::Archive(true)) {
                let toast = format!("toast-{}", ws.next_toast_id);
                ws.next_toast_id += 1;
                let undo = format!("{CMD_UNDO_ARCHIVE}{id}:{key}");
                ws.shell.push_toast(
                    ToastItem::new(toast, s::DESKTOP_ARCHIVED, Tone::Neutral)
                        .with_action(s::REDESIGN_PORTAL_PROJECTS_UNDO, undo),
                );
                cx.notify();
            }
        });
    })
    .detach();
}

fn failed(ws: &mut WingsWorkspace, key: &str, id: &str, back: Change, cx: &mut C<'_>) {
    if let Some(row) = ws.workspace.sidebar.fleet.chat_mut(key, id) {
        back.apply(row);
    }
    let title = match back {
        Change::Pin(_) | Change::Unread(_) => s::ERRORS_GENERIC_FAILURE,
        // `back` undoes a restore by archiving again.
        Change::Archive(true) => s::DESKTOP_UNARCHIVE_FAILED,
        Change::Archive(false) => s::DESKTOP_ARCHIVE_FAILED,
    };
    ws.toast(title, None, Tone::Warning, cx);
}

/// Runs a toast's Undo. Returns whether `cmd` was one of ours.
pub(crate) fn handle_command(ws: &mut WingsWorkspace, cmd: &str, cx: &mut C<'_>) -> bool {
    let Some(rest) = cmd.strip_prefix(CMD_UNDO_ARCHIVE) else {
        return false;
    };
    if let Some((id, key)) = rest.split_once(':') {
        let (id, key) = (id.to_owned(), key.to_owned());
        change_chat(ws, key, id, Change::Archive(false), false, cx);
    }
    true
}

/// Key of agent `profile` on `machine`.
#[cfg(test)]
pub(crate) fn key(machine: &str, profile: &str) -> String {
    encode_fleet_agent_target(machine, profile)
}

#[cfg(test)]
#[path = "fleet_machines_tests.rs"]
pub(crate) mod tests;
