//! Scoped target capture and dispatch for tab context-menu actions.
//!
//! Matches Hermes Desktop `session-tile.tsx:1259-1279`: every action from a tab's
//! context menu targets that tab's owning chat, agent, and machine directly without
//! switching the visible tab first, and refuses cleanly if the tab shifted, closed,
//! or its connection changed while the menu was open.

use std::collections::HashMap;

use gpui::{BorrowAppContext, Context, Global, Window, WindowId};
use wings_i18n::generated::strings as s;
use wings_protocol::core::Phase;
use wings_protocol::remote_owner::is_remote;
use wings_shell::model::{ShellAction, ToastTone as Tone};
use wings_sidebar::fleet_state::{ChatOp, FleetAction, RemoteProjects};
use wings_sidebar::model::{
    BranchClusterModel, ChatRowModel, ProjectRowModel, SessionMenuOwner, SidebarAction as SA,
};

use crate::delete_modal::DeleteSessionState;
use crate::export_unopened_glue::export_session_owned;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_view_guard, open_or_focus, restore_view_guard};
use crate::live_project::pinned as lp;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace as Ws};
use crate::workspace_actions::session_actions::session_move_fallback::{
    Move, file_session, reload_session, set_session_archived_for, sync_displayed_view_after,
};
use crate::workspace_actions::tab_glue;
use crate::workspace_mutations::norm_profile;

type Cx<'a> = Context<'a, Ws>;

/// Captured identity of the tab whose context menu opened.
#[derive(Clone)]
pub(crate) struct TabMenuTarget {
    pub(crate) view_id: Option<u64>,
    pub(crate) tab_id: String,
    pub(crate) session: String,
    pub(crate) profile: String,
    pub(crate) title: String,
    pub(crate) pinned: bool,
    pub(crate) canonical_bot: bool,
    pub(crate) generation: u64,
    pub(crate) projects: Vec<(String, String, bool)>,
}

#[derive(Default)]
struct TabMenuTargets(HashMap<WindowId, TabMenuTarget>);
impl Global for TabMenuTargets {}

fn row_matches(row: &ChatRowModel, sid: &str) -> bool {
    row.id == sid || row.matches_stored_id(sid)
}

fn cluster_has(clusters: &[BranchClusterModel], sid: &str) -> bool {
    clusters.iter().any(|c| {
        std::iter::once(&c.parent)
            .chain(c.children.iter())
            .any(|r| row_matches(r, sid))
    })
}

fn project_has(project: &ProjectRowModel, sid: &str) -> bool {
    cluster_has(&project.clusters, sid) || project.sessions.iter().any(|r| row_matches(r, sid))
}

fn cached_project_has(ws: &Ws, profile: &str, project_id: &str, sid: &str) -> bool {
    let want = norm_profile(profile);
    let Some((key, list)) = ws
        .live
        .cached_projects
        .iter()
        .find(|(k, _)| norm_profile(k) == want)
    else {
        return false;
    };
    list.iter()
        .find(|p| p.id == project_id)
        .is_some_and(|p| p.session_ids.iter().any(|id| id == sid))
        || ws
            .live
            .cached_project_sessions
            .get(&(key.clone(), project_id.to_owned()))
            .is_some_and(|rows| rows.iter().any(|r| r.id == sid))
}

fn map_projects(
    ws: &Ws,
    profile: &str,
    projects: &[ProjectRowModel],
    sid: &str,
) -> Vec<(String, String, bool)> {
    projects
        .iter()
        .map(|p| {
            let current = project_has(p, sid) || cached_project_has(ws, profile, &p.id, sid);
            (p.id.clone(), p.name.clone(), current)
        })
        .collect()
}

fn cached_project_choices(ws: &Ws, profile: &str, session_id: &str) -> Vec<(String, String, bool)> {
    let want = norm_profile(profile);
    let Some((key, list)) = ws
        .live
        .cached_projects
        .iter()
        .find(|(k, _)| norm_profile(k) == want)
    else {
        return Vec::new();
    };
    list.iter()
        .filter(|p| !p.archived && !p.is_no_project)
        .map(|p| {
            let current = p.session_ids.iter().any(|id| id == session_id)
                || ws
                    .live
                    .cached_project_sessions
                    .get(&(key.clone(), p.id.clone()))
                    .is_some_and(|rows| rows.iter().any(|r| r.id == session_id));
            (p.id.clone(), p.name.clone(), current)
        })
        .collect()
}

/// Returns `(project_id, name, is_current)` strictly for `profile`'s projects.
pub(crate) fn project_choices_for(
    ws: &Ws,
    profile: &str,
    session_id: &str,
) -> Vec<(String, String, bool)> {
    let sb = &ws.workspace.sidebar;
    if is_remote(profile) {
        if let Some(RemoteProjects::Loaded(projects)) = sb.fleet.projects.get(profile) {
            return map_projects(ws, profile, projects, session_id);
        }
        return cached_project_choices(ws, profile, session_id);
    }
    let want = norm_profile(profile);
    if let Some((_, projects)) = sb
        .agent_projects
        .iter()
        .find(|(k, _)| norm_profile(k) == want)
        && !projects.is_empty()
    {
        return map_projects(ws, profile, projects, session_id);
    }
    let selected = sb
        .agents
        .iter()
        .any(|a| norm_profile(&a.profile) == want && a.selected)
        || sb.selected_agent.as_deref().map(norm_profile) == Some(want)
        || norm_profile(&ws.workspace.active_profile) == want;
    if selected && !sb.projects.is_empty() {
        return map_projects(ws, profile, &sb.projects, session_id);
    }
    let cached = cached_project_choices(ws, profile, session_id);
    if !cached.is_empty() {
        return cached;
    }
    if sb.selected_agent.is_none() && sb.agent_projects.is_empty() {
        return map_projects(ws, profile, &sb.projects, session_id);
    }
    Vec::new()
}

/// Returns whether `(tab_id, profile, session_id)` is currently marked unread without
/// reading another agent's same-ID row.
pub(crate) fn is_tab_unread(ws: &Ws, tab_id: &str, profile: &str, session_id: &str) -> bool {
    if ws.shell.tabs.iter().any(|t| t.id == tab_id && t.unread) {
        return true;
    }
    let sb = &ws.workspace.sidebar;
    if is_remote(profile) {
        return sb.fleet.chat(profile, session_id).is_some_and(|r| r.unread);
    }
    let want = norm_profile(profile);
    if norm_profile(&ws.workspace.active_profile) == want && sb.is_session_unread(session_id) {
        return true;
    }
    let unread_in = |cs: &[BranchClusterModel]| {
        cs.iter().any(|c| {
            std::iter::once(&c.parent)
                .chain(c.children.iter())
                .any(|r| row_matches(r, session_id) && r.unread)
        })
    };
    sb.agent_clusters
        .iter()
        .any(|(k, cs)| norm_profile(k) == want && unread_in(cs))
        || sb.agent_projects.iter().any(|(k, ps)| {
            norm_profile(k) == want
                && ps.iter().any(|p| {
                    unread_in(&p.clusters)
                        || p.sessions
                            .iter()
                            .any(|r| row_matches(r, session_id) && r.unread)
                })
        })
}

fn tab_title(ws: &Ws, tab_id: &str, live_title: Option<&str>) -> String {
    if let Some(title) = live_title.map(str::trim).filter(|t| !t.is_empty()) {
        return title.to_owned();
    }
    ws.shell
        .tabs
        .iter()
        .find(|t| t.id == tab_id)
        .map(|t| t.title.clone())
        .unwrap_or_default()
}

/// Returns whether `(profile, session_id)` is pinned as a chat session (not tab strip).
pub(crate) fn is_tab_session_pinned(ws: &Ws, profile: &str, session_id: &str) -> bool {
    if session_id.trim().is_empty() {
        return false;
    }
    if is_remote(profile) {
        return ws
            .workspace
            .sidebar
            .fleet
            .chat(profile, session_id)
            .is_some_and(|r| r.pinned);
    }
    if ws.is_live_mode() {
        return lp::is_live_session_pinned(ws, profile, session_id);
    }
    ws.workspace
        .sidebar
        .pinned
        .iter()
        .any(|r| row_matches(r, session_id))
}

fn toggle_tab_pin(ws: &mut Ws, target: &TabMenuTarget, w: &mut Window, cx: &mut Cx<'_>) {
    ws.dismiss_sidebar_menus();
    let (profile, session) = (target.profile.clone(), target.session.clone());
    if is_remote(&profile) {
        let Some(http) = crate::remote_chats::client_of(ws, &profile) else {
            let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
            return ws.toast(s::SIDEBAR_ROW_PIN, m, Tone::Warning, cx);
        };
        let next = !target.pinned;
        let had_row = ws
            .workspace
            .sidebar
            .fleet
            .chat_mut(&profile, &session)
            .is_some();
        let prev = if let Some(row) = ws.workspace.sidebar.fleet.chat_mut(&profile, &session) {
            let old = row.pinned;
            row.pinned = next;
            old
        } else {
            target.pinned
        };
        let gen_id = ws.live.connection_generation;
        let (p_bg, s_bg) = (profile.clone(), session.clone());
        let (tx, rx) = async_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("wings-tab-pin".into())
            .spawn(move || {
                let res = crate::live_rest::toggle_pin_session(&http, &p_bg, &s_bg, next);
                let _ = tx.send_blocking(res);
            });
        if spawned.is_err() {
            if had_row && let Some(row) = ws.workspace.sidebar.fleet.chat_mut(&profile, &session) {
                row.pinned = prev;
            }
            return ws.toast(
                s::SIDEBAR_ROW_PIN,
                Some("Failed to update pin.".into()),
                Tone::Warning,
                cx,
            );
        }
        cx.spawn(async move |weak, cx| {
            let res = rx
                .recv()
                .await
                .unwrap_or_else(|_| Err("Pin request canceled.".into()));
            let _ = weak.update(cx, |ws, cx| {
                if ws.live.connection_generation != gen_id || !ws.is_live_mode() {
                    return;
                }
                match res {
                    Ok(pinned) => {
                        if let Some(row) = ws.workspace.sidebar.fleet.chat_mut(&profile, &session) {
                            row.pinned = pinned;
                        }
                        ws.live.last_projection_key = None;
                        ws.project_client_now(cx);
                    }
                    Err(msg) => {
                        if had_row
                            && let Some(row) =
                                ws.workspace.sidebar.fleet.chat_mut(&profile, &session)
                        {
                            row.pinned = prev;
                        }
                        ws.toast(s::SIDEBAR_ROW_PIN, Some(msg), Tone::Warning, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        return;
    }
    if ws.connection_mode == ConnectionMode::Connected {
        let now = is_tab_session_pinned(ws, &profile, &session);
        if now == target.pinned {
            ws.set_pin(&profile, &session, !now, w, cx);
        }
    } else if ws.is_live_mode() {
        let m = Some("Connect to a gateway to pin this chat.".into());
        ws.toast(s::SIDEBAR_ROW_PIN, m, Tone::Warning, cx);
    } else {
        ws.workspace.sidebar.apply(SA::TogglePin(session));
    }
}

fn resolve_now(ws: &Ws, tab_id: &str, cx: &Cx<'_>) -> Option<TabMenuTarget> {
    if ws.is_live_mode() {
        let view = *ws.live.tab_view_ids.get(tab_id)?;
        let client = &cx.try_global::<Pcg>()?.0;
        let tab = client.tabs.iter().find(|t| t.view_id == view)?;
        let session = tab.chat.stored.clone();
        let profile = tab.profile.clone();
        let title = tab_title(ws, tab_id, Some(&tab.chat.title));
        let pinned = is_tab_session_pinned(ws, &profile, &session);
        let canonical_bot = tab.bot_root.is_some();
        let projects = project_choices_for(ws, &profile, &session);
        return Some(TabMenuTarget {
            view_id: Some(view),
            tab_id: tab_id.to_owned(),
            session,
            profile,
            title,
            pinned,
            canonical_bot,
            generation: ws.live.connection_generation,
            projects,
        });
    }
    let tab = ws.shell.tabs.iter().find(|t| t.id == tab_id)?;
    let rec = ws.workspace.sessions.get(tab_id);
    let profile = rec.map_or_else(
        || ws.workspace.active_profile.clone(),
        |r| r.profile.clone(),
    );
    let title = rec.map_or_else(|| tab.title.clone(), |r| r.title.clone());
    let session = if tab.has_session {
        tab_id.to_owned()
    } else {
        String::new()
    };
    let pinned = is_tab_session_pinned(ws, &profile, &session);
    let projects = project_choices_for(ws, &profile, &session);
    Some(TabMenuTarget {
        view_id: None,
        tab_id: tab_id.to_owned(),
        session,
        profile,
        title,
        pinned,
        canonical_bot: false,
        generation: ws.live.connection_generation,
        projects,
    })
}

/// Records the target of the just-opened tab context menu for this window.
pub(crate) fn record_target(
    ws: &Ws,
    tab_id: &str,
    w: &Window,
    cx: &mut Cx<'_>,
) -> Option<TabMenuTarget> {
    let target = resolve_now(ws, tab_id, cx);
    let win_id = w.window_handle().window_id();
    cx.update_default_global::<TabMenuTargets, _>(|state, app| {
        let live = app.windows();
        state
            .0
            .retain(|id, _| live.iter().any(|w| w.window_id() == *id));
        state.0.remove(&win_id);
        if let Some(ref target) = target {
            state.0.insert(win_id, target.clone());
        }
    });
    target
}

fn live_target_valid(ws: &Ws, target: &TabMenuTarget, cx: &Cx<'_>) -> bool {
    let Some(view) = target.view_id else {
        return false;
    };
    if target.generation != ws.live.connection_generation
        || ws.live.tab_view_ids.get(&target.tab_id).copied() != Some(view)
        || ws.live.tabs_elsewhere.contains(&view)
    {
        return false;
    }
    cx.try_global::<Pcg>().is_some_and(|g| {
        g.0.tabs.iter().any(|t| {
            t.view_id == view
                && norm_profile(&t.profile) == norm_profile(&target.profile)
                && (target.session.is_empty() || t.owns_session(&target.session))
        })
    })
}

fn take_target(ws: &Ws, tab_id: &str, w: &Window, cx: &mut Cx<'_>) -> Option<TabMenuTarget> {
    let win_id = w.window_handle().window_id();
    let recorded = cx
        .has_global::<TabMenuTargets>()
        .then(|| cx.update_default_global::<TabMenuTargets, _>(|state, _| state.0.remove(&win_id)))
        .flatten();
    if ws.is_live_mode() {
        if ws.shell.tab_context_menu.is_some() {
            let target = recorded?;
            return (ws.shell.tab_context_menu.as_deref() == Some(tab_id)
                && target.tab_id == tab_id
                && live_target_valid(ws, &target, cx))
            .then_some(target);
        }
        return resolve_now(ws, tab_id, cx);
    }
    if ws.shell.tab_context_menu.is_some()
        && let Some(target) = recorded
        && target.tab_id == tab_id
        && ws.shell.tabs.iter().any(|t| t.id == tab_id)
    {
        return Some(target);
    }
    resolve_now(ws, tab_id, cx)
}

fn explicit_owner(ws: &Ws, profile: &str) -> SessionMenuOwner {
    let conn = ws.workspace.connection_id.trim();
    SessionMenuOwner {
        profile: Some(profile.to_owned()),
        connection_id: (!is_remote(profile) && !conn.is_empty()).then(|| conn.to_owned()),
    }
}

fn hold_probe(verb: &str, session: &str) -> Option<SA> {
    let id = session.to_owned();
    Some(match verb {
        "pin" => SA::TogglePin(id),
        "rename" => SA::RenameSession(id),
        "branch" => SA::BranchSession(id),
        "export" => SA::ExportSession(id),
        "reload" => SA::ReloadSession(id),
        "archive" => SA::ArchiveSession(id),
        "delete" => SA::DeleteSession(id),
        "window" => SA::OpenSessionInNewWindow(id),
        "unread" => SA::ToggleUnread(id),
        _ if verb.starts_with("color-") => SA::SetSessionColor {
            session_id: id,
            color: None,
        },
        _ if verb.starts_with("project-") => SA::MoveSessionToProject {
            session_id: id,
            project_id: None,
        },
        _ => return None,
    })
}

fn reload_tab_view(ws: &mut Ws, target: &TabMenuTarget, w: &mut Window, cx: &mut Cx<'_>) {
    ws.dismiss_sidebar_menus();
    let Some(view_id) = target.view_id else {
        let owner = explicit_owner(ws, &target.profile);
        reload_session(ws, target.session.clone(), Some(owner), w, cx);
        return;
    };
    let online = cx.try_global::<Pcg>().is_some_and(|g| {
        g.0.tabs
            .iter()
            .find(|t| t.view_id == view_id)
            .is_some_and(|t| g.0.phase_for(t) == Phase::Online)
    });
    if !online {
        let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        ws.toast(s::ZONES_RELOAD, m, Tone::Warning, cx);
        return;
    }
    let orig_displayed = ws
        .live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| displayed_view_id(ws));
    let refreshed = cx.update_global::<Pcg, _>(|g, _| {
        let Some((_, prev)) = focus_view_guard(&mut g.0, view_id) else {
            return false;
        };
        g.0.refresh_chat();
        restore_view_guard(&mut g.0, prev);
        true
    });
    if refreshed {
        if orig_displayed == Some(view_id) {
            (ws.live.last_timeline_rev, ws.live.last_projection_key) = (None, None);
        }
        sync_displayed_view_after(ws, orig_displayed, w, cx);
    }
}

fn toggle_tab_unread(ws: &mut Ws, target: &TabMenuTarget, w: &mut Window, cx: &mut Cx<'_>) {
    ws.dismiss_sidebar_menus();
    let next = !is_tab_unread(ws, &target.tab_id, &target.profile, &target.session);
    if is_remote(&target.profile) {
        if ws.is_live_mode() && cx.has_global::<Pcg>() {
            cx.update_global::<Pcg, _>(|g, _| {
                g.0.set_tab_unread(&target.profile, &target.session, next);
            });
            ws.live.last_projection_key = None;
            ws.project_client_now(cx);
        }
        if ws
            .workspace
            .sidebar
            .fleet
            .chat(&target.profile, &target.session)
            .is_some()
        {
            let act = FleetAction::Chat {
                agent: target.profile.clone(),
                session: target.session.clone(),
                op: ChatOp::ToggleUnread,
            };
            crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines::dispatch(
                ws, act, w, cx,
            );
        }
        return;
    }
    if norm_profile(&target.profile) == norm_profile(&ws.workspace.active_profile) {
        ws.workspace
            .sidebar
            .apply(SA::ToggleUnread(target.session.clone()));
    }
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| {
            g.0.set_tab_unread(&target.profile, &target.session, next);
        });
        ws.live.last_projection_key = None;
        ws.project_client_now(cx);
    }
}

fn move_tab_to_project(
    ws: &mut Ws,
    target: &TabMenuTarget,
    project_id: Option<String>,
    cx: &mut Cx<'_>,
) {
    ws.dismiss_sidebar_menus();
    if !ws.is_live_mode() {
        return;
    }
    let far = is_remote(&target.profile);
    if !far && !ws.is_live_online(cx) {
        let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        ws.toast(
            crate::workspace_actions::session_actions::MOVE_PROJECT_FAILED,
            m,
            Tone::Warning,
            cx,
        );
        return;
    }
    let mv = Move {
        profile: target.profile.clone(),
        session: target.session.clone(),
        project: project_id,
        announce: true,
    };
    file_session(ws, mv, cx);
}

/// Runs a tab context-menu verb against its own tab without switching the active tab.
pub(crate) fn run(ws: &mut Ws, verb: &str, tab_id: &str, w: &mut Window, cx: &mut Cx<'_>) {
    if verb == "branch" && ws.is_live_mode() {
        let branch = super::take_branch(ws, tab_id, w, cx);
        let _ = take_target(ws, tab_id, w, cx);
        ws.shell.apply_action(&ShellAction::DismissTabMenu);
        if let Some(target) = branch {
            let far = is_remote(&target.profile);
            let probe = SA::BranchSession(target.session.clone());
            let slot_offline = far
                && target.view.is_some_and(|view| {
                    cx.try_global::<Pcg>().is_none_or(|g| {
                        g.0.tabs
                            .iter()
                            .find(|t| t.view_id == view)
                            .is_none_or(|t| g.0.phase_for(t) != Phase::Online)
                    })
                });
            if slot_offline {
                let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
                ws.toast("Branch chat", m, Tone::Warning, cx);
            } else if far || !crate::saved_sidebar::holds(ws, &probe, cx) {
                crate::workspace::sounds_glue::branch_target(ws, target, w, cx);
            }
        }
        cx.notify();
        return;
    }
    let target = take_target(ws, tab_id, w, cx);
    ws.shell.apply_action(&ShellAction::DismissTabMenu);
    if verb == "close-all" {
        tab_glue::close_all_tabs(ws, w, cx);
        return;
    }
    let Some(target) = target else {
        cx.notify();
        return;
    };
    if target.session.is_empty() {
        cx.notify();
        return;
    }
    if !is_remote(&target.profile)
        && let Some(probe) = hold_probe(verb, &target.session)
        && crate::saved_sidebar::holds(ws, &probe, cx)
    {
        cx.notify();
        return;
    }
    let (session, profile, title) = (
        target.session.clone(),
        target.profile.clone(),
        target.title.clone(),
    );
    match verb {
        "pin" => toggle_tab_pin(ws, &target, w, cx),
        "copy-id" => ws.copy_session_id(session, cx),
        "rename" if !target.canonical_bot => {
            ws.begin_rename_of(&session, title, Some(profile), w, cx)
        }
        "toggle-agent-name" if target.canonical_bot => {
            crate::workspace::stage_pill::menu::toggle(ws, cx);
        }
        "delete" => {
            ws.begin_delete_session(&session, w, cx);
            if let Some(d) = ws.delete.as_mut().filter(|d| !d.busy) {
                *d = DeleteSessionState::with_profile(session, title, profile);
            }
        }
        "archive" => set_session_archived_for(ws, profile, session, true, cx),
        "branch" => ws.handle_sidebar_action(SA::BranchSession(session), w, cx),
        "export" => {
            let owner = explicit_owner(ws, &profile);
            export_session_owned(ws, session, Some(owner), cx);
        }
        "reload" => reload_tab_view(ws, &target, w, cx),
        "window" if ws.is_live_mode() => {
            if open_or_focus(ws, session, profile, w, cx).opened() {
                ws.toast("Opened in new window", None, Tone::Neutral, cx);
            }
        }
        "window" => ws.handle_sidebar_action(SA::OpenSessionInNewWindow(session), w, cx),
        "unread" => toggle_tab_unread(ws, &target, w, cx),
        _ if verb.starts_with("color-") => {
            if let Some(SA::SetSessionColor { session_id, color }) =
                super::action(ws, verb, &session)
            {
                ws.set_session_color(session_id, color, cx);
            }
        }
        "project-none" => {
            if target.projects.iter().any(|(_, _, current)| *current) {
                move_tab_to_project(ws, &target, None, cx);
            }
        }
        _ if let Some(at) = verb
            .strip_prefix("project-")
            .and_then(|p| p.parse::<usize>().ok()) =>
        {
            if let Some((pid, _, current)) = target.projects.get(at)
                && !*current
            {
                move_tab_to_project(ws, &target, Some(pid.clone()), cx);
            }
        }
        _ => {}
    }
    cx.notify();
}
