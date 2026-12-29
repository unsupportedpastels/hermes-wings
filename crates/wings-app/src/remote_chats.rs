//! The chat menu for chats on another machine.
//!
//! Every request names the machine-and-agent key, so it goes out on that machine's own connection
//! under the agent's own name, and changes only that machine's rows here.

use gpui::{BorrowAppContext, Context, Window};
use wings_protocol::http_proxy::HttpProxyClient;
use wings_protocol::remote_owner;
use wings_protocol::sidebar_model::PortalProject;
use wings_sidebar::fleet_state::{ChatOp, RemoteProjects};
use wings_sidebar::model::{
    ChatRowModel, ContextSubmenu, ProjectRowModel, SessionMenuOwner, SidebarAction,
};

use crate::delete_modal::DeleteSessionState;
use crate::remote_tabs::{self, Place};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::session_move_fallback::{Move, file_session};

type C<'a> = Context<'a, WingsWorkspace>;

/// The client that reaches `profile`: its own machine's, or this window's.
pub(crate) fn client_of(ws: &WingsWorkspace, profile: &str) -> Option<HttpProxyClient> {
    if remote_owner::is_remote(profile) {
        return HttpProxyClient::new(remote_owner::account(profile)?).ok();
    }
    ws.secondary.upstream().http_client()
}

/// Runs a menu entry other than pin and archive on chat `session` of agent `key`.
pub(crate) fn run(
    ws: &mut WingsWorkspace,
    key: &str,
    session: String,
    op: ChatOp,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    ws.dismiss_sidebar_menus();
    match op {
        ChatOp::OpenTab => remote_tabs::open(ws, key, session, Place::Tab, w, cx),
        ChatOp::OpenWindow => remote_tabs::open(ws, key, session, Place::Window, w, cx),
        ChatOp::Rename => {
            let title = title(ws, key, &session);
            ws.begin_rename_of(&session, title, Some(key.to_owned()), w, cx);
        }
        ChatOp::Delete => {
            let title = title(ws, key, &session);
            ws.begin_delete_session(&session, w, cx);
            if let Some(asked) = ws.delete.as_mut().filter(|d| !d.busy) {
                *asked = DeleteSessionState::with_profile(session, title, key.to_owned());
            }
        }
        ChatOp::Branch => {
            crate::workspace::sounds_glue::branch_session_of(ws, Some(key), session, w, cx);
        }
        ChatOp::Export => {
            let owner = SessionMenuOwner {
                profile: Some(key.to_owned()),
                connection_id: None,
            };
            let title = title(ws, key, &session);
            crate::export_unopened_glue::export_unopened_session(
                ws,
                session,
                title,
                Some(owner),
                cx,
            );
        }
        ChatOp::Move(project) => {
            let mv = Move {
                profile: key.to_owned(),
                session,
                project,
                announce: true,
            };
            file_session(ws, mv, cx);
            show_projects(ws, key);
        }
        // Handled with pin and archive, which they mirror.
        ChatOp::ToggleUnread | ChatOp::Unarchive => {}
    }
}

fn title(ws: &WingsWorkspace, key: &str, session: &str) -> String {
    let row = ws.workspace.sidebar.fleet.chat(key, session);
    row.map_or_else(String::new, |r| r.title.clone())
}

/// Opens a submenu of the chat menu.
pub(crate) fn set_submenu(
    ws: &mut WingsWorkspace,
    submenu: Option<ContextSubmenu>,
    cx: &mut C<'_>,
) {
    let sidebar = &mut ws.workspace.sidebar;
    let changed = sidebar.apply(SidebarAction::SetContextSubmenu(submenu));
    let agent = sidebar.fleet.menu_chat.as_ref().map(|(agent, _)| agent);
    if submenu == Some(ContextSubmenu::MoveToProject)
        && let Some(agent) = agent.cloned()
    {
        load_projects(ws, &agent, cx);
    }
    if changed {
        cx.notify();
    }
}

/// Reads projects once, for sharing or when "Move to project" is opened.
pub(crate) fn load_projects(ws: &mut WingsWorkspace, key: &str, cx: &mut C<'_>) {
    let known = ws.workspace.sidebar.fleet.projects.get(key);
    if known.is_some_and(|p| *p != RemoteProjects::Failed) {
        return;
    }
    let fleet = &mut ws.workspace.sidebar.fleet;
    let Some(http) = remote_owner::account(key).and_then(|a| HttpProxyClient::new(a).ok()) else {
        fleet
            .projects
            .insert(key.to_owned(), RemoteProjects::Failed);
        return;
    };
    fleet
        .projects
        .insert(key.to_owned(), RemoteProjects::Loading);
    let gen_id = ws.live.connection_generation;
    let address = http.connection().url.clone();
    let query = format!("profile={}", crate::live_rest::percent_encode(key));
    let (tx, rx) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("wings-fleet-projects".into())
        .spawn(move || {
            let path = "/api/profiles/projects/tree";
            let read = crate::live_rest::proxy_get(&http, path, Some(query), "projects");
            let _ = tx.send_blocking(read);
        });
    let key = key.to_owned();
    if spawned.is_err() {
        fleet.projects.insert(key, RemoteProjects::Failed);
        return;
    }
    // A project tree contains chat membership, not the names of its agents. The latter
    // come from the owning machine's list, and only matter on a multi-agent machine.
    let multiple = remote_owner::decode(&key).is_some_and(|(machine, _)| {
        ws.workspace
            .sidebar
            .fleet_groups
            .iter()
            .any(|g| g.connection_id == machine && g.agents.len() > 1)
    });
    let listed = (multiple && cx.has_global::<crate::globals::ProtocolClientGlobal>()).then(|| {
        project_call(
            &key,
            "projects.list",
            serde_json::json!({"profile":key}),
            cx,
        )
    });
    cx.spawn(async move |weak, cx| {
        let read = rx.recv().await.unwrap_or_else(|_| Err(String::new()));
        let members = match listed {
            Some(answer) => answer.recv().await.ok().and_then(Result::ok),
            None => None,
        };
        let _ = weak.update(cx, |ws, cx| {
            if multiple && cx.has_global::<crate::globals::ProtocolClientGlobal>() {
                release(cx);
            }
            if ws.live.connection_generation != gen_id
                || remote_owner::account(&key).is_none_or(|c| c.url != address)
            {
                return;
            }
            match read {
                Ok(tree) => {
                    let mut list = crate::live_rest::parse_projects_response(&tree, &key);
                    crate::live_client::sync::project_reads::join_agents(
                        &mut list,
                        members.as_ref(),
                        &[],
                    );
                    ws.live.set_cached_projects(key.clone(), list);
                    show_projects(ws, &key);
                }
                Err(_) => {
                    let failed = RemoteProjects::Failed;
                    ws.workspace.sidebar.fleet.projects.insert(key, failed);
                }
            }
            cx.notify();
        });
    })
    .detach();
}

/// Shows agent `key`'s projects as they are known now.
pub(crate) fn show_projects(ws: &mut WingsWorkspace, key: &str) {
    let Some(list) = ws.live.cached_projects.get(key) else {
        return;
    };
    let shown = list
        .iter()
        .filter(|p| !p.archived && !p.is_no_project)
        .map(row);
    let loaded = RemoteProjects::Loaded(shown.collect());
    ws.workspace
        .sidebar
        .fleet
        .projects
        .insert(key.to_owned(), loaded);
}

fn row(project: &PortalProject) -> ProjectRowModel {
    let chat = |id: &String| ChatRowModel {
        id: id.clone(),
        ..ChatRowModel::default()
    };
    ProjectRowModel {
        id: project.id.clone(),
        name: project.name.clone(),
        agents: project
            .agents
            .clone()
            .map(|mut names| {
                if names.is_empty()
                    && let Some(owner) = &project.profile
                {
                    names.push(remote_owner::wire_profile(owner).to_owned());
                }
                names
            })
            .unwrap_or_default(),
        icon: project.icon.clone(),
        color: project.color.clone(),
        sessions: project.session_ids.iter().map(chat).collect(),
        ..ProjectRowModel::default()
    }
}

/// Sends a project call to another machine, over its own connection.
pub(crate) fn project_call(
    key: &str,
    method: &'static str,
    params: serde_json::Value,
    cx: &mut C<'_>,
) -> async_channel::Receiver<Result<serde_json::Value, String>> {
    cx.update_global::<crate::globals::ProtocolClientGlobal, _>(|g, _| {
        g.0.owned_rpc(key, method, params)
    })
}

/// Hangs up on machines nothing here uses any more.
pub(crate) fn release(cx: &mut C<'_>) {
    cx.update_global::<crate::globals::ProtocolClientGlobal, _>(|g, _| g.0.release_idle_remotes());
}

#[cfg(test)]
#[path = "remote_chats_tests.rs"]
mod tests;
