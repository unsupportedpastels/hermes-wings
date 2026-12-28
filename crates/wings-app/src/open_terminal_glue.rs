//! Workspace glue for `OpenSessionInTerminal` and idempotent `SetPinned` sidebar actions.

use gpui::{Context, Window};
use wings_i18n::generated::strings as s;
use wings_platform::external_terminal::{
    OpenInTerminalRequest, OpenTerminalError, is_local_gateway_url, open_session_in_terminal,
    resolve_hermes_binary,
};
use wings_protocol::ssh_remote::is_ssh;
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::agents::agent_order::machine_order_key;
use wings_sidebar::model::{
    BranchClusterModel, ChatRowModel, ProjectRowModel, SidebarAction as SA, session_drag as sd,
};
use wings_sidebar::state::SidebarState;

use super::super::archive_undo;
use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::live_bridge::run_off_thread;
use crate::live_project::pinned as lp;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

fn trimmed_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn find_row_in_clusters<'a>(
    clusters: &'a [BranchClusterModel],
    session_id: &str,
) -> Option<&'a ChatRowModel> {
    clusters
        .iter()
        .flat_map(|cluster| std::iter::once(&cluster.parent).chain(cluster.children.iter()))
        .find(|row| row.id == session_id)
}

fn find_row_in_projects<'a>(
    projects: &'a [ProjectRowModel],
    session_id: &str,
) -> Option<&'a ChatRowModel> {
    projects.iter().find_map(|project| {
        if project.clusters.is_empty() {
            project.sessions.iter().find(|row| row.id == session_id)
        } else {
            find_row_in_clusters(&project.clusters, session_id)
        }
    })
}

fn find_sidebar_row<'a>(sidebar: &'a SidebarState, session_id: &str) -> Option<&'a ChatRowModel> {
    if let Some(row) = sidebar.pinned.iter().find(|row| row.id == session_id) {
        return Some(row);
    }
    if let Some(row) = find_row_in_projects(&sidebar.projects, session_id) {
        return Some(row);
    }
    if let Some(row) = find_row_in_clusters(&sidebar.clusters, session_id) {
        return Some(row);
    }
    let mut project_keys: Vec<&str> = sidebar.agent_projects.keys().map(String::as_str).collect();
    project_keys.sort_unstable();
    for key in project_keys {
        if let Some(row) = sidebar
            .agent_projects
            .get(key)
            .and_then(|list| find_row_in_projects(list, session_id))
        {
            return Some(row);
        }
    }
    let mut cluster_keys: Vec<&str> = sidebar.agent_clusters.keys().map(String::as_str).collect();
    cluster_keys.sort_unstable();
    for key in cluster_keys {
        if let Some(row) = sidebar
            .agent_clusters
            .get(key)
            .and_then(|list| find_row_in_clusters(list, session_id))
        {
            return Some(row);
        }
    }
    None
}

/// Returns `true` when `ws` is connected to a non-cloud, loopback gateway in live mode.
pub(crate) fn is_local_connection(ws: &WingsWorkspace) -> bool {
    ws.is_live_mode()
        && ws.connection_mode == ConnectionMode::Connected
        && !ws
            .workspace
            .sidebar
            .is_cloud_connection(&ws.workspace.connection_id)
        && ws
            .secondary
            .upstream()
            .active_connection()
            .is_some_and(|c| is_local_gateway_url(&c.url) && !is_ssh(&c.url))
}

pub(crate) fn is_remote_session(sidebar: &SidebarState, session_id: &str) -> bool {
    let Some(row) = find_sidebar_row(sidebar, session_id) else {
        return false;
    };
    let Some(cid) = row.connection_id.as_deref().map(str::trim) else {
        return false;
    };
    if cid.is_empty() {
        return false;
    }
    sidebar.is_cloud_connection(cid)
        || machine_order_key(Some(cid)) != machine_order_key(sidebar.connection_id.as_deref())
}

/// Evaluates whether `Open in terminal` may be shown, using an injected CLI-presence probe.
pub(crate) fn can_open_in_terminal_with(
    ws: &WingsWorkspace,
    session_id: Option<&str>,
    has_hermes_binary: impl FnOnce() -> bool,
) -> bool {
    is_local_connection(ws)
        && !session_id.is_some_and(|sid| is_remote_session(&ws.workspace.sidebar, sid))
        && has_hermes_binary()
}

/// Evaluates whether `Open in terminal` should be visible for `session_id`.
pub(crate) fn can_open_in_terminal(ws: &WingsWorkspace, session_id: Option<&str>) -> bool {
    can_open_in_terminal_with(ws, session_id, || {
        resolve_hermes_binary(std::env::var_os("PATH").as_deref()).is_some()
    })
}

/// Lazily refreshes `sidebar.can_open_in_terminal` when a session context menu opens.
pub(crate) fn refresh_menu_capability(ws: &mut WingsWorkspace, session_id: &str) {
    ws.workspace.sidebar.can_open_in_terminal = can_open_in_terminal(ws, Some(session_id));
}

/// Lazily resolves `(cwd, profile)` for `session_id` at invoke time.
pub(crate) fn resolve_session_terminal_target(
    ws: &WingsWorkspace,
    session_id: &str,
    cx: &Context<WingsWorkspace>,
) -> OpenInTerminalRequest {
    let mut cwd: Option<String> = None;
    let mut profile: Option<String> = None;

    let mut keys: Vec<&(String, String)> = ws.live.cached_project_sessions.keys().collect();
    keys.sort_unstable();
    for key in keys {
        if let Some(found) = ws
            .live
            .cached_project_sessions
            .get(key)
            .and_then(|rows| rows.iter().find(|row| row.id == session_id))
        {
            cwd = cwd.or_else(|| trimmed_non_empty(found.cwd.as_deref()));
            profile = profile.or_else(|| trimmed_non_empty(found.profile.as_deref()));
            break;
        }
    }

    if (cwd.is_none() || profile.is_none())
        && let Some(global) = cx.try_global::<ClientGlobal>()
        && let Some(tab) = global
            .0
            .tabs
            .iter()
            .find(|tab| tab.chat.id == session_id || tab.chat.stored == session_id)
    {
        cwd = cwd.or_else(|| {
            trimmed_non_empty(tab.chat.cwd.as_deref()).or_else(|| {
                trimmed_non_empty(tab.draft_directory.as_ref().map(|d| d.path.as_str()))
            })
        });
        profile = profile.or_else(|| trimmed_non_empty(Some(tab.profile.as_str())));
    }

    if profile.is_none()
        && let Some(row) = find_sidebar_row(&ws.workspace.sidebar, session_id)
    {
        profile = trimmed_non_empty(row.profile.as_deref());
    }
    if cwd.is_none() && ws.workspace.active_session_id.as_deref() == Some(session_id) {
        cwd = trimmed_non_empty(ws.shell.status_bar.cwd.as_deref());
    }
    if profile.is_none() {
        profile = Some(norm_profile(&ws.workspace.active_profile).to_owned());
    }

    OpenInTerminalRequest {
        session_id: session_id.to_owned(),
        profile,
        cwd,
    }
}

/// Handles `OpenSessionInTerminal` and `SetPinned`, returning `true` when consumed.
pub(crate) fn dispatch_action(
    ws: &mut WingsWorkspace,
    action: &SA,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    match action {
        SA::OpenSessionInTerminal(id) => open_session(ws, id, w, cx),
        SA::SetPinned { session_id, pinned } => set_pinned(ws, session_id, *pinned, w, cx),
        _ => return false,
    }
    true
}

fn open_session(
    ws: &mut WingsWorkspace,
    session_id: &str,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    open_session_with(ws, session_id, |req| open_session_in_terminal(&req), w, cx);
}

fn open_session_with(
    ws: &mut WingsWorkspace,
    session_id: &str,
    launch: impl FnOnce(OpenInTerminalRequest) -> Result<(), OpenTerminalError> + Send + 'static,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.dismiss_sidebar_menus();
    if !is_local_connection(ws) || is_remote_session(&ws.workspace.sidebar, session_id) {
        return cx.notify();
    }
    let req = resolve_session_terminal_target(ws, session_id, cx);
    let gen_id = ws.live.connection_generation;
    cx.spawn_in(w, async move |weak, cx| {
        let res = run_off_thread("wings-open-terminal", move || launch(req)).await;
        let _ = weak.update_in(cx, |ws, _, cx| {
            if ws.is_stale_conn(gen_id) || !ws.is_live_mode() {
                return;
            }
            match res {
                Some(Ok(())) | Some(Err(OpenTerminalError::Denied)) => {}
                Some(Err(err)) => {
                    let msg = archive_undo::sanitize_live_error(ws, &err.to_string(), cx);
                    ws.push_toast(s::SIDEBAR_ROW_OPEN_IN_TERMINAL, msg, Tone::Warning);
                    cx.notify();
                }
                None => {
                    ws.push_toast(
                        s::SIDEBAR_ROW_OPEN_IN_TERMINAL,
                        Some(s::ERRORS_GENERIC_FAILURE.into()),
                        Tone::Warning,
                    );
                    cx.notify();
                }
            }
        });
    })
    .detach();
    cx.notify();
}

fn set_pinned(
    ws: &mut WingsWorkspace,
    session_id: &str,
    pinned: bool,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    // Only a drop carries a qualified owner. Shift-clicks must still be unique at release.
    let drag_profile = sd::take_pending_pin_profile(cx, session_id, pinned);
    let Some(profile) = drag_profile
        .clone()
        .or_else(|| ws.sidebar_mutation_profile(session_id, true, cx))
    else {
        return;
    };
    if ws.connection_mode == ConnectionMode::Connected {
        let dismissed =
            ws.workspace.sidebar.dismiss_context_menu() | ws.workspace.sidebar.close_filter_menu();
        let owner = lp::resolve_pin_owner_profile(ws, session_id, pinned, Some(&profile));
        let was_pinned = lp::is_live_session_pinned(ws, &owner, session_id);
        if was_pinned != pinned {
            ws.set_pin(&owner, session_id, pinned, w, cx);
        } else if dismissed {
            cx.notify();
        }
    } else if sd::apply_set_pinned_for_profile(
        &mut ws.workspace.sidebar,
        session_id,
        drag_profile.as_deref(),
        pinned,
    ) {
        cx.notify();
    }
}

#[cfg(test)]
#[path = "open_terminal_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "open_terminal_w12_tests.rs"]
mod w12_tests;
