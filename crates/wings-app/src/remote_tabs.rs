//! Chats of other machines open in this window, beside this machine's own.
//!
//! Each uses its machine's own connection. The sidebar keeps showing this machine; what names the
//! agent of the open chat changes with the chat.

use gpui::{BorrowAppContext, Context, Window};
use wings_composer::model::portal_placeholder;
use wings_i18n::generated::strings as s;
use wings_overview::model::{AgentOverviewModel, RoutineRowModel};
use wings_protocol::core::Client;
use wings_protocol::remote_owner;
use wings_shell::model::ToastTone as Tone;

use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::LiveState;
use crate::workspace::WingsWorkspace;

/// What this machine's agent is called while a chat of another machine is in front.
#[derive(Clone, Debug)]
pub(crate) struct HomeNames {
    profile: String,
    agent: AgentOverviewModel,
    routines: Vec<RoutineRowModel>,
    routines_failure: bool,
    name: String,
    placeholder: String,
}

/// The name of agent `key` on another machine.
pub(crate) fn agent_name(ws: &LoadedWorkspace, key: &str) -> Option<String> {
    let (machine, profile) = remote_owner::decode(key)?;
    let group = ws.sidebar.fleet_groups.iter();
    let agent = group
        .filter(|g| g.connection_id == machine)
        .flat_map(|g| &g.agents)
        .find(|a| a.target_profile == profile);
    let name = agent
        .map(|a| a.display_name.trim())
        .filter(|n| !n.is_empty());
    Some(name.unwrap_or(profile).to_owned())
}

/// The agent's name when a chat of another machine is in front.
pub(crate) fn front(client: &Client, ws: &LoadedWorkspace) -> Option<String> {
    agent_name(ws, client.profile())
}

pub(crate) fn enter(ws: &mut LoadedWorkspace, live: &mut LiveState, key: &str, name: String) {
    let machine = remote_owner::decode(key).map(|(machine, _)| machine.to_owned());
    let agent = AgentOverviewModel {
        profile: key.to_owned(),
        display_name: name.clone(),
        owner_connection_id: machine,
        ..AgentOverviewModel::default()
    };
    live.projects_rpc.home_names = Some(HomeNames {
        profile: std::mem::replace(&mut ws.active_profile, key.to_owned()),
        agent: std::mem::replace(&mut ws.overview.agent, agent),
        routines: std::mem::take(&mut ws.overview.routines),
        routines_failure: std::mem::take(&mut ws.overview.routines_failure),
        placeholder: std::mem::replace(&mut ws.composer.placeholder, portal_placeholder(&name)),
        name: std::mem::replace(&mut ws.transcript.agent_name, name),
    });
    // A matching wire profile on this machine is not a snapshot of the other one.
    if let Some(rows) = live.cached_routines.get(key) {
        ws.overview.routines.clone_from(rows);
    }
}

pub(crate) fn leave(ws: &mut LoadedWorkspace, live: &mut LiveState) {
    if let Some(home) = live.projects_rpc.home_names.take() {
        ws.active_profile = home.profile;
        ws.overview.agent = home.agent;
        ws.overview.routines = home.routines;
        ws.overview.routines_failure = home.routines_failure;
        ws.composer.placeholder = home.placeholder;
        ws.transcript.agent_name = home.name;
    }
}

/// This machine's agent in front, or last in front.
pub(crate) fn home_profile(ws: &WingsWorkspace) -> &str {
    let home = ws.live.projects_rpc.home_names.as_ref();
    home.map_or(&ws.workspace.active_profile, |h| &h.profile)
}

/// Puts this machine in front while its own news is handled; `None` when it already is.
pub(crate) fn pause(cx: &mut Context<WingsWorkspace>) -> Option<u64> {
    cx.update_global::<Pcg, _>(|g, _| {
        let front = g.0.focus_home();
        (front != g.0.agent_slot()).then_some(front)
    })
}

/// Undoes [`pause`].
pub(crate) fn resume(
    ws: &mut WingsWorkspace,
    front: Option<u64>,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some(slot) = front else {
        return;
    };
    cx.update_global::<Pcg, _>(|g, _| g.0.focus_slot(slot));
    if ws.live.projects_rpc.home_names.is_none() {
        ws.project_client_now(cx);
    }
}

/// Where a chat of another machine opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Here,
    Tab,
    Window,
}

/// Opens chat `session` of agent `key` over its machine's own connection.
pub(crate) fn open(
    ws: &mut WingsWorkspace,
    key: &str,
    session: String,
    place: Place,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if place == Place::Window {
        if crate::live_client::helpers::open_or_focus(ws, session, key.to_owned(), w, cx).opened() {
            ws.toast("Opened in new window", None, Tone::Neutral, cx);
        }
        return;
    }
    if !cx.has_global::<Pcg>() {
        return;
    }
    ws.cancel_voice();
    ws.flush_live_draft_now(cx);
    crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
    let opened = cx.update_global::<Pcg, _>(|g, _| match place {
        Place::Here => g.0.open_remote_in_place(key, &session),
        _ => g.0.open_session_in_new_tab(key, &session),
    });
    if opened {
        ws.sync_live_after(w, cx);
    } else {
        ws.toast(s::ERRORS_GENERIC_FAILURE, None, Tone::Warning, cx);
    }
}

/// Whether chat `session` of agent `profile` is open in a tab.
pub(crate) fn is_open(profile: &str, session: &str, cx: &Context<WingsWorkspace>) -> bool {
    let own = crate::workspace_mutations::norm_profile;
    cx.try_global::<Pcg>().is_some_and(|g| {
        let mut tabs = g.0.tabs.iter();
        tabs.any(|t| own(&t.profile) == own(profile) && t.owns_session(session))
    })
}
