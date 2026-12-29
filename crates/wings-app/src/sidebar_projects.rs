//! Carries out what the sidebar's project rows and menus ask for.

use std::path::{Path, PathBuf};

use gpui::{BorrowAppContext, ClipboardItem, Context, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::core::types::ProjectDirectory;
use wings_protocol::sidebar_model::PortalProject;
use wings_shell::model::{ToastItem, ToastTone as Tone};
use wings_sidebar::model::{ProjectAction, ProjectOwner, ProjectTarget, SidebarAction};
use wings_sidebar::sidebar_layout::LayoutAction;
use wings_sidebar::sidebar_order::{moved_onto, nudged, owner_key, visible_project_ids};
use wings_sidebar::sidebar_states::ListState;
use wings_webview::guards::real_web_view_denied;

use super::{
    METHOD_CREATE, METHOD_DELETE, METHOD_UPDATE, ProjectRpc, create_params, delete_params,
    dispatch as send, local, rename_params, resolve_project_profile, validate_project_id,
    validate_project_name,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::project_rpcs_ext::{PendingChat, reproject};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::session_move_fallback as moves;
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

type C<'a> = Context<'a, WingsWorkspace>;

const METHOD_SET_AGENTS: &str = "projects.set_agents";
const CMD_UNDO_CREATE: &str = "cmd:undo-project-create:";

/// A project resolved to the agent that owns it on the connected machine.
struct Owned {
    profile: String,
    id: String,
}

fn is_connected(ws: &WingsWorkspace, owner: &ProjectOwner) -> bool {
    let connected = ws.workspace.connection_id.trim();
    owner
        .connection_id
        .as_deref()
        .is_none_or(|c| owner_key(Some(c), "") == owner_key(Some(connected), ""))
}

fn resolve(ws: &WingsWorkspace, target: &ProjectTarget) -> Option<Owned> {
    let id = validate_project_id(&target.id)?.to_owned();
    let profile = match &target.owner {
        Some(owner) if is_connected(ws, owner) => norm_profile(&owner.profile).to_owned(),
        Some(_) => return None,
        None => resolve_project_profile(ws, &id)?,
    };
    Some(Owned { profile, id })
}

fn text(key: &str, name: &str, value: &str) -> String {
    format_i18n_1(key, name, value, value)
}

pub(crate) fn dispatch(
    ws: &mut WingsWorkspace,
    action: ProjectAction,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    // The appearance picker stays open for a second choice.
    if !matches!(action, ProjectAction::SetAppearance { .. }) {
        ws.dismiss_sidebar_menus();
    }
    cx.notify();
    match action {
        ProjectAction::OpenCreate {
            owner,
            move_session,
        } => crate::create_project_dialog::open(ws, owner, move_session, w, cx),
        ProjectAction::NewChat(t) => new_chat(ws, &t, w, cx),
        ProjectAction::Reveal(t) => reveal(ws, &t, cx),
        ProjectAction::CopyPath(t) => {
            if let Some(path) = project_path(ws, &t) {
                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                ws.toast(s::COMMON_COPIED, Some(path), Tone::Success, cx);
            }
        }
        ProjectAction::AddFolder(t) => {
            let Some(o) = resolve(ws, &t) else { return };
            let title = s::RIGHT_SIDEBAR_REMOTE_PICKER_TITLE;
            let picked = crate::folder_picker::pick(ws, title, &o.profile, None, Some(w), cx);
            add_folder_with(ws, &t, picked, w, cx);
        }
        ProjectAction::SetAppearance {
            target,
            color,
            icon,
        } => set_appearance(ws, &target, color, icon, cx),
        ProjectAction::SetActive { target, active } => {
            if let Some(o) = resolve(ws, &target) {
                let id = active.then_some(o.id.as_str());
                let _ = ws.set_active_project(Some(&o.profile), id, w, cx);
            }
        }
        ProjectAction::Rename { target, name } => rename(ws, &target, &name, cx),
        ProjectAction::Delete(t) => delete(ws, &t, true, cx),
        ProjectAction::Share(t) => crate::share_project::open(ws, t, w, cx),
        ProjectAction::Unshare(t) => unshare(ws, &t, cx),
        ProjectAction::Nudge { target, up } => {
            reorder(ws, &target, |list, id| nudged(list, id, up), cx);
        }
        ProjectAction::Reorder { target, onto } => {
            reorder(ws, &target, |list, id| moved_onto(list, id, &onto), cx);
        }
    }
}

fn project_path(ws: &WingsWorkspace, target: &ProjectTarget) -> Option<String> {
    let o = resolve(ws, target)?;
    let path = local::find(ws, &o.profile, &o.id)?
        .primary_path
        .as_deref()?;
    Some(path.trim().to_owned()).filter(|p| !p.is_empty())
}

fn reveal(ws: &mut WingsWorkspace, target: &ProjectTarget, cx: &mut C<'_>) {
    let Some(path) = project_path(ws, target) else {
        return;
    };
    match crate::live_bridge_helpers::validate_host_open_path(&path, false) {
        Ok(found) if !real_web_view_denied() => cx.reveal_path(&found),
        Ok(_) => {}
        Err(_) => ws.toast(s::SIDEBAR_PROJECTS_REVEAL, Some(path), Tone::Warning, cx),
    }
}

fn rename(ws: &mut WingsWorkspace, target: &ProjectTarget, name: &str, cx: &mut C<'_>) {
    let (Some(o), Some(name)) = (resolve(ws, target), validate_project_name(name)) else {
        return;
    };
    let undo = local::edit(ws, &o.profile, &o.id, |p| p.name.clone_from(&name));
    reproject(ws, cx);
    let rpc = ProjectRpc {
        params: rename_params(&o.profile, &o.id, &name),
        profile: o.profile,
        method: METHOD_UPDATE,
        fail_title: s::SIDEBAR_ROW_RENAME_FAILED,
        undo,
        done: None,
    };
    send(ws, rpc, cx);
}

fn set_appearance(
    ws: &mut WingsWorkspace,
    target: &ProjectTarget,
    color: Option<Option<String>>,
    icon: Option<Option<String>>,
    cx: &mut C<'_>,
) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let mut params = json!({ "profile": o.profile, "id": o.id });
    // The server clears a field on an empty string and keeps an absent one.
    for (key, value) in [("color", &color), ("icon", &icon)] {
        if let Some(v) = value {
            params[key] = Value::String(v.clone().unwrap_or_default());
        }
    }
    let undo = local::edit(ws, &o.profile, &o.id, |p| {
        if let Some(v) = &color {
            p.color.clone_from(v);
        }
        if let Some(v) = &icon {
            p.icon.clone_from(v);
        }
    });
    reproject(ws, cx);
    let rpc = ProjectRpc {
        profile: o.profile,
        method: METHOD_UPDATE,
        params,
        fail_title: s::SIDEBAR_PROJECTS_MENU_APPEARANCE,
        undo,
        done: None,
    };
    send(ws, rpc, cx);
}

fn delete(ws: &mut WingsWorkspace, target: &ProjectTarget, announce: bool, cx: &mut C<'_>) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let name = local::find(ws, &o.profile, &o.id).map(|p| p.name.clone());
    let undo = local::remove(ws, &o.profile, &o.id);
    reproject(ws, cx);
    let rpc = ProjectRpc {
        params: delete_params(&o.profile, &o.id),
        profile: o.profile,
        method: METHOD_DELETE,
        fail_title: s::DESKTOP_DELETE_FAILED,
        undo,
        done: Some(Box::new(move |ws, res, cx| {
            if let (true, Ok(_), Some(name)) = (announce, res, name) {
                let msg = text("redesign.portalProjects.deletedToast", "project", &name);
                ws.toast(&msg, None, Tone::Neutral, cx);
            }
        })),
    };
    send(ws, rpc, cx);
}

fn unshare(ws: &mut WingsWorkspace, target: &ProjectTarget, cx: &mut C<'_>) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let owner = wings_protocol::remote_owner::wire_profile(&o.profile);
    let agents = local::find(ws, &o.profile, &o.id).and_then(|p| p.agents.clone());
    let left: Vec<String> = agents
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !norm_profile(a).eq_ignore_ascii_case(owner))
        .collect();
    if left.is_empty() {
        return;
    }
    share(ws, target, left, cx);
}

/// Shows the project to exactly the agents `next`.
pub(crate) fn share(
    ws: &mut WingsWorkspace,
    target: &ProjectTarget,
    next: Vec<String>,
    cx: &mut C<'_>,
) {
    let Some(o) = resolve(ws, target).filter(|_| !next.is_empty()) else {
        return;
    };
    let Some(change) = local::Sharing::new(ws, &o.profile, &o.id, next.clone()) else {
        return;
    };
    let undo = change.apply(&mut ws.live.cached_projects);
    reproject(ws, cx);
    let rpc = ProjectRpc {
        params: json!({ "profile": o.profile, "id": o.id, "agents": next }),
        profile: o.profile,
        method: METHOD_SET_AGENTS,
        fail_title: s::SIDEBAR_PROJECTS_SHARE_AGENTS,
        undo,
        done: Some(Box::new(move |ws, result, cx| {
            if result.is_ok() {
                crate::live_client::sync::project_reads::publish_sharing(ws, &change, cx);
            }
        })),
    };
    send(ws, rpc, cx);
}

fn add_folder_with(
    ws: &mut WingsWorkspace,
    target: &ProjectTarget,
    picked: impl Future<Output = Option<Vec<PathBuf>>> + 'static,
    w: &mut Window,
    cx: &mut C<'_>,
) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let gen_id = ws.live.connection_generation;
    cx.spawn_in(w, async move |weak, cx| {
        let Some(folder) = picked.await.and_then(|p| p.into_iter().next()) else {
            return;
        };
        let reply = weak.update_in(cx, |ws, w, cx| {
            let project = local::find(ws, &o.profile, &o.id)?;
            let first = project.primary_path.is_none();
            let name = project.name.clone();
            (ws.live.connection_generation == gen_id).then_some(())?;
            let path = folder.to_string_lossy();
            let options = (None, first);
            let rx = ws.add_project_folder(Some(&o.profile), &o.id, &path, options, w, cx);
            Some((rx, name))
        });
        if let Ok(Some((rx, name))) = reply
            && let Ok(Ok(Some(_))) = rx.recv().await
        {
            let _ = weak.update(cx, |ws, cx| {
                let msg = text(
                    "redesign.portalProjects.attachedFolderToast",
                    "project",
                    &name,
                );
                ws.toast(&msg, None, Tone::Success, cx);
            });
        }
    })
    .detach();
}

/// Creates `name`, then files `move_session` into it. `done` hears whether it worked.
pub(crate) fn create(
    ws: &mut WingsWorkspace,
    profile: &str,
    name: &str,
    (folder, agents): (Option<&Path>, &[String]),
    move_session: Option<String>,
    done: impl FnOnce(&mut WingsWorkspace, bool, &mut C<'_>) + 'static,
    cx: &mut C<'_>,
) {
    let folder = folder.map(|f| f.to_string_lossy().into_owned());
    let owner = profile.to_owned();
    let mut params = create_params(profile, name, folder.as_deref());
    if !agents.is_empty() {
        params["agents"] = json!(agents);
    }
    let rpc = ProjectRpc {
        profile: owner.clone(),
        method: METHOD_CREATE,
        params,
        fail_title: s::SIDEBAR_PROJECTS_CREATE_FAILED,
        undo: local::Undo::default(),
        done: Some(Box::new(move |ws, res, cx| {
            let created = res
                .ok()
                .and_then(|v| PortalProject::parse_single_result(v, &owner).ok());
            done(ws, created.is_some(), cx);
            let Some(project) = created else {
                return;
            };
            let msg = text(
                "redesign.portalProjects.createdToast",
                "project",
                &project.name,
            );
            let gen_id = ws.live.connection_generation;
            let mut toast =
                ToastItem::new(format!("toast-{}", ws.next_toast_id), msg, Tone::Success);
            ws.next_toast_id += 1;
            let undo = format!("{CMD_UNDO_CREATE}{gen_id}:{owner}:{}", project.id);
            toast = toast.with_action(s::REDESIGN_PORTAL_PROJECTS_UNDO, undo);
            ws.shell.push_toast(toast);
            if let Some(sid) = move_session {
                file_session(ws, &owner, &sid, &project.id, cx);
            }
        })),
    };
    send(ws, rpc, cx);
}

/// Runs a toast's Undo. Returns whether `cmd` was one of ours.
pub(crate) fn handle_command(ws: &mut WingsWorkspace, cmd: &str, cx: &mut C<'_>) -> bool {
    let Some(rest) = cmd.strip_prefix(CMD_UNDO_CREATE) else {
        return false;
    };
    let mut parts = rest.splitn(3, ':');
    if let (Some(gen_id), Some(profile), Some(id)) = (parts.next(), parts.next(), parts.next())
        && gen_id.parse() == Ok(ws.live.connection_generation)
    {
        let owner = ProjectOwner {
            connection_id: None,
            profile: profile.to_owned(),
        };
        let target = ProjectTarget {
            owner: Some(owner),
            id: id.to_owned(),
        };
        delete(ws, &target, false, cx);
    }
    true
}

fn new_chat(ws: &mut WingsWorkspace, target: &ProjectTarget, w: &mut Window, cx: &mut C<'_>) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let path = project_path(ws, target);
    if norm_profile(&ws.workspace.active_profile) == o.profile {
        ws.start_new_chat(w, cx);
    } else {
        ws.open_agent(o.profile.clone(), true, w, cx);
    }
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    let view = cx.update_global::<Pcg, _>(|g, _| {
        let gateway = g.0.gateway_url()?.to_owned();
        let selected = g.0.selected;
        let tab = g.0.tabs.get_mut(selected)?;
        // A tab that already holds a chat is not the draft this call opened.
        if norm_profile(&tab.profile) != o.profile || !tab.chat.id.is_empty() {
            return None;
        }
        if let Some(path) = path {
            tab.draft_directory = Some(ProjectDirectory {
                gateway,
                profile: tab.profile.clone(),
                path,
            });
        }
        Some(tab.view_id)
    });
    if let Some(view_id) = view {
        let pending = &mut ws.live.projects_rpc.pending_chats;
        pending.retain(|p| p.view_id != view_id);
        pending.push(PendingChat {
            view_id,
            profile: o.profile,
            project_id: o.id,
        });
    }
}

/// Handles requests that arrange the sidebar. Its own state changes first.
pub(crate) fn dispatch_layout(ws: &mut WingsWorkspace, action: LayoutAction, cx: &mut C<'_>) {
    let sidebar = &mut ws.workspace.sidebar;
    sidebar.apply(SidebarAction::Layout(action.clone()));
    crate::sidebar_order_glue::flush(ws, None);
    cx.notify();
    match action {
        LayoutAction::FileChat {
            profile,
            session,
            machine,
            project,
        } => {
            let own = ws.workspace.sidebar.connection_id.as_deref();
            if machine != wings_sidebar::agents::agent_order::machine_order_key(own) {
                return;
            }
            let Some(o) = resolve(ws, &project) else {
                return;
            };
            if norm_profile(profile.as_deref().unwrap_or_default()) != o.profile {
                return;
            }
            let mv = moves::Move {
                profile: o.profile,
                session,
                project: Some(o.id),
                announce: true,
            };
            moves::file_session(ws, mv, cx);
        }
        LayoutAction::MarkAllRead => mark_all_read(ws, cx),
        LayoutAction::OpenRecoveryGuide => {
            crate::workspace_actions::browser_pane::open_external(ws, RECOVERY_GUIDE_URL, cx);
        }
        LayoutAction::RetryList if ws.is_live_mode() && cx.has_global::<Pcg>() => {
            cx.update_global::<Pcg, _>(|g, _| g.0.list(false));
            sync_list_state(ws, cx);
        }
        _ => {}
    }
}

/// Unread marks live on this computer, so this sends nothing, as on main.
fn mark_all_read(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    wings_sidebar::sidebar_states::clear_unread(&mut ws.workspace.sidebar);
    if ws.is_live_mode() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| g.0.mark_all_chats_read());
        ws.live.last_projection_key = None;
        reproject(ws, cx);
    }
}

const RECOVERY_GUIDE_URL: &str = "https://hermes-agent.nousresearch.com/docs/user-guide/session-storage-recovery#when-the-three-steps-do-not-work";

/// Follows the active agent's chat list: being read, failed, or here.
fn sync_list_state(ws: &mut WingsWorkspace, cx: &C<'_>) {
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return;
    };
    let unread = client.chats_unconfirmed() && client.list_failed;
    let next = if !ws.is_live_mode() || (!client.sessions.is_empty() && !unread) {
        ListState::Ready
    } else if client.listing() {
        ListState::Loading
    } else if client.list_failed {
        ListState::Failed
    } else {
        ListState::Ready
    };
    let layout = &mut ws.workspace.sidebar.layout;
    layout.list = next;
    layout.damaged.clone_from(&client.storage_corrupt);
}

/// Copies the server's active projects to the sidebar.
pub(crate) fn sync_active(ws: &mut WingsWorkspace) {
    let next = ws.live.projects_rpc.active_map();
    if ws.workspace.sidebar.active_projects != next {
        ws.workspace.sidebar.active_projects = next;
    }
}

/// Runs with every sidebar sync. Files new chats once they have a stored id.
pub(crate) fn on_sync(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    sync_active(ws);
    sync_list_state(ws, cx);
    crate::damaged_chats::sync(ws, cx);
    if ws.live.projects_rpc.pending_chats.is_empty() || !cx.has_global::<Pcg>() {
        return;
    }
    let mut ready = Vec::new();
    let tabs = &cx.global::<Pcg>().0.tabs;
    ws.live.projects_rpc.pending_chats.retain(|p| {
        let Some(tab) = tabs.iter().find(|t| t.view_id == p.view_id) else {
            return false;
        };
        let id = tab.chat.id.trim();
        if !id.is_empty() {
            ready.push((p.clone(), id.to_owned()));
        }
        id.is_empty()
    });
    for (p, sid) in ready {
        file_session(ws, &p.profile, &sid, &p.project_id, cx);
    }
}

fn file_session(ws: &mut WingsWorkspace, profile: &str, sid: &str, id: &str, cx: &mut C<'_>) {
    let mv = moves::Move {
        profile: profile.to_owned(),
        session: sid.to_owned(),
        project: Some(id.to_owned()),
        announce: false,
    };
    moves::file_session(ws, mv, cx);
}

fn reorder(
    ws: &mut WingsWorkspace,
    target: &ProjectTarget,
    change: impl FnOnce(&[String], &str) -> Option<Vec<String>>,
    cx: &mut C<'_>,
) {
    let Some(o) = resolve(ws, target) else {
        return;
    };
    let sb = &mut ws.workspace.sidebar;
    let rows = sb
        .agent_projects
        .iter()
        .find(|(k, _)| norm_profile(k) == o.profile)
        .map_or(&sb.projects, |(_, v)| v);
    let key = owner_key(sb.connection_id.as_deref(), &o.profile);
    let current = sb.layout.projects.get(&key).cloned().unwrap_or_default();
    let visible = visible_project_ids(rows, Some(&current));
    if let Some(next) = change(&visible, &o.id) {
        let merged = wings_sidebar::sidebar_order::merge_visible(&current, &next);
        sb.layout.projects.insert(key, merged);
        sb.layout.dirty = true;
        crate::sidebar_order_glue::flush(ws, None);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "sidebar_projects_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "sidebar_layout_tests.rs"]
mod layout_tests;
