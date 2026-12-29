//! Sidebar project CRUD dispatch (`projects.create`, `projects.update`, `projects.delete`).
//!
//! Verified against `tui_gateway/contracts/projects_pets.py` and
//! `tui_gateway/methods_projects.py` (no `/api/projects` REST route exists in `web_routers/`).

use gpui::{BorrowAppContext, Context, Window};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::sidebar_model::{NO_PROJECT_ID, PortalProject};
use wings_shell::model::ToastTone as Tone;
use wings_sidebar::model::SidebarAction as SA;
use wings_webview::embed::bot_screen_page::is_valid_scope_id;

#[path = "project_local.rs"]
pub(crate) mod local;
#[path = "open_terminal_glue.rs"]
pub(crate) mod open_terminal_glue;
#[path = "sidebar_projects.rs"]
pub(crate) mod sidebar_projects;

use super::archive_undo;
use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::remote_chats;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

/// JSON-RPC method for creating a stored project (`ProjectsCreateParams`).
pub(crate) const METHOD_CREATE: &str = "projects.create";
/// JSON-RPC method for patching a stored project's display fields (`ProjectsUpdateParams`).
pub(crate) const METHOD_UPDATE: &str = "projects.update";
/// JSON-RPC method for deleting a stored project (`ProjectIdParams`).
pub(crate) const METHOD_DELETE: &str = "projects.delete";
/// Maximum permitted trimmed project name length in Unicode scalar values.
pub(crate) const MAX_PROJECT_NAME_CHARS: usize = 80;

use crate::live_client::fleet_roster_fetch::fleet_sidebar_glue::fleet_machines;

type Done = Box<dyn FnOnce(&mut WingsWorkspace, Result<&Value, ()>, &mut Context<WingsWorkspace>)>;

/// One project mutation: the call, and how to take its local preview back if it fails.
pub(crate) struct ProjectRpc {
    pub(crate) profile: String,
    pub(crate) method: &'static str,
    pub(crate) params: Value,
    pub(crate) fail_title: &'static str,
    pub(crate) undo: local::Undo,
    /// Runs after the reply was applied, or with `Err` once a failure was shown.
    pub(crate) done: Option<Done>,
}

/// Returns `Some(raw)` when `raw` is a valid explicit project scope identifier.
pub(crate) fn validate_project_id(raw: &str) -> Option<&str> {
    (is_valid_scope_id(raw) && raw != NO_PROJECT_ID).then_some(raw)
}

/// Returns the trimmed project name when its Unicode scalar length is in `1..=80`
/// and it contains no control characters.
pub(crate) fn validate_project_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    ((1..=MAX_PROJECT_NAME_CHARS).contains(&len) && !trimmed.chars().any(char::is_control))
        .then(|| trimmed.to_owned())
}

/// Builds a `projects.create` JSON-RPC parameter object matching `ProjectsCreateParams`.
pub(crate) fn create_params(profile: &str, name: &str, folder: Option<&str>) -> Value {
    match folder {
        Some(path) => json!({
            "profile": profile, "name": name, "folders": [path], "primary_path": path
        }),
        None => json!({ "profile": profile, "name": name, "folders": [] }),
    }
}

/// Builds a `projects.update` JSON-RPC parameter object for renaming (`ProjectsUpdateParams`).
pub(crate) fn rename_params(profile: &str, project_id: &str, name: &str) -> Value {
    json!({ "profile": profile, "id": project_id, "name": name })
}

/// Builds a `projects.delete` JSON-RPC parameter object matching `ProjectIdParams`.
pub(crate) fn delete_params(profile: &str, project_id: &str) -> Value {
    json!({ "profile": profile, "id": project_id })
}

pub(crate) fn resolve_create_profile(ws: &WingsWorkspace, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let candidate = if trimmed.is_empty() {
        norm_profile(&ws.workspace.active_profile)
    } else {
        trimmed
    };
    is_valid_scope_id(candidate).then(|| candidate.to_owned())
}

pub(crate) fn resolve_project_profile(ws: &WingsWorkspace, project_id: &str) -> Option<String> {
    let sb = &ws.workspace.sidebar;
    let found = if sb.projects.iter().any(|p| p.id == project_id) {
        ws.workspace.active_profile.as_str()
    } else {
        let mut keys: Vec<&str> = sb.agent_projects.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys.into_iter()
            .find(|k| {
                sb.agent_projects
                    .get(*k)
                    .is_some_and(|list| list.iter().any(|p| p.id == project_id))
            })
            .unwrap_or(ws.workspace.active_profile.as_str())
    };
    let candidate = norm_profile(found);
    is_valid_scope_id(candidate).then(|| candidate.to_owned())
}

/// Handles project CRUD [`SidebarAction`] variants, returning `true` when consumed.
pub(crate) fn dispatch_action(
    ws: &mut WingsWorkspace,
    action: &SA,
    w: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    match action {
        SA::Project(action) => sidebar_projects::dispatch(ws, action.clone(), w, cx),
        SA::Layout(action) => sidebar_projects::dispatch_layout(ws, action.clone(), cx),
        SA::Fleet(action) => fleet_machines::dispatch(ws, action.clone(), w, cx),
        SA::OpenContextMenu { session_id, .. } => {
            open_terminal_glue::refresh_menu_capability(ws, session_id);
            return false;
        }
        _ => return open_terminal_glue::dispatch_action(ws, action, w, cx),
    }
    true
}

/// Sends `rpc`, or undoes its local preview when the owning agent is offline.
pub(crate) fn dispatch(ws: &mut WingsWorkspace, rpc: ProjectRpc, cx: &mut Context<WingsWorkspace>) {
    if wings_protocol::remote_owner::is_remote(&rpc.profile) {
        return dispatch_remote(ws, rpc, cx);
    }
    if ws.is_live_mode() && crate::project_rpcs_ext::is_target_online(ws, &rpc.profile, cx) {
        return dispatch_live(ws, rpc, cx);
    }
    let reason = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
    fail(ws, rpc.fail_title, reason, rpc.undo, rpc.done, cx);
}

fn fail(
    ws: &mut WingsWorkspace,
    title: &str,
    reason: Option<String>,
    undo: local::Undo,
    done: Option<Done>,
    cx: &mut Context<WingsWorkspace>,
) {
    undo.restore(ws);
    crate::project_rpcs_ext::reproject(ws, cx);
    ws.push_toast(title, reason, Tone::Warning);
    if let Some(done) = done {
        done(ws, Err(()), cx);
    }
    cx.notify();
}

/// Applies a mutation's reply to the one project it names. The list is not read again;
/// changes from elsewhere arrive as `projects.changed`.
fn apply_reply(ws: &mut WingsWorkspace, profile: &str, method: &str, params: &Value, val: &Value) {
    ws.live.projects_rpc.invalidate_listed(profile);
    if method == METHOD_DELETE {
        ws.live.projects_rpc.record_active_from(profile, val);
        if let Some(id) = params["id"].as_str() {
            local::remove(ws, profile, id);
            local::forget_sessions(ws, profile, id);
        }
    } else if let Ok(project) = PortalProject::parse_single_result(val, profile) {
        local::upsert(ws, profile, &project, method == METHOD_CREATE);
    }
}

/// Sends `rpc` to the other machine that owns the project.
fn dispatch_remote(ws: &WingsWorkspace, rpc: ProjectRpc, cx: &mut Context<WingsWorkspace>) {
    let generation = ws.live.connection_generation;
    let url = wings_protocol::remote_owner::account(&rpc.profile).map(|c| c.url);
    let sent = rpc.params.clone();
    let rx = remote_chats::project_call(&rpc.profile, rpc.method, sent, cx);
    cx.spawn(async move |weak, cx| {
        let res = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into()));
        let _ = weak.update(cx, |ws, cx| {
            remote_chats::release(cx);
            if generation != ws.live.connection_generation
                || url != wings_protocol::remote_owner::account(&rpc.profile).map(|c| c.url)
            {
                return;
            }
            match res {
                Ok(val) => {
                    apply_reply(ws, &rpc.profile, rpc.method, &rpc.params, &val);
                    if let Some(done) = rpc.done {
                        done(ws, Ok(&val), cx);
                    }
                    remote_chats::show_projects(ws, &rpc.profile);
                    cx.notify();
                }
                Err(err) => {
                    let msg = archive_undo::sanitize_live_error(ws, &err, cx);
                    fail(ws, rpc.fail_title, msg, rpc.undo, rpc.done, cx);
                }
            }
        });
    })
    .detach();
}

fn dispatch_live(ws: &mut WingsWorkspace, rpc: ProjectRpc, cx: &mut Context<WingsWorkspace>) {
    if !crate::project_rpcs_ext::is_target_online(ws, &rpc.profile, cx) {
        return;
    }
    let gen_id = ws.live.connection_generation;
    let target_url = ws.gateway_url.clone();
    let ProjectRpc {
        profile,
        method,
        params,
        fail_title,
        undo,
        done,
    } = rpc;
    let Some(target_slot) = cx
        .global::<ClientGlobal>()
        .0
        .project_target_slot(Some(&profile))
    else {
        return;
    };
    let slot_epoch = crate::project_rpcs_ext::current_slot_epoch(&profile, cx);
    let sent = params.clone();
    let rx =
        cx.update_global::<ClientGlobal, _>(|g, _| g.0.project_rpc(Some(&profile), method, sent));
    cx.spawn(async move |weak, cx| {
        let res = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err(s::ERRORS_GENERIC_FAILURE.into()));
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.connection_generation != gen_id
                || ws.gateway_url != target_url
                || !ws.is_live_mode()
            {
                return;
            }
            ws.live
                .projects_rpc
                .sync_target(gen_id, target_url.as_deref());
            if !crate::project_rpcs_ext::is_slot_epoch_fresh(
                ws,
                &profile,
                target_slot,
                slot_epoch,
                cx,
            ) {
                return;
            }
            match res {
                Ok(val) => {
                    apply_reply(ws, &profile, method, &params, &val);
                    crate::project_rpcs_ext::reproject(ws, cx);
                    if let Some(done) = done {
                        done(ws, Ok(&val), cx);
                    }
                    cx.notify();
                }
                Err(err) if PortalProject::is_rpc_method_not_found(&err) => {
                    if let Some((slot, epoch)) = slot_epoch {
                        ws.live.projects_rpc.mark_unsupported(slot, epoch, method);
                    }
                    let msg = if method == METHOD_CREATE {
                        s::SIDEBAR_PROJECTS_STALE_BACKEND
                    } else {
                        crate::project_rpcs_ext::UNSUPPORTED_PROJECT_RPC
                    };
                    fail(ws, fail_title, Some(msg.into()), undo, done, cx);
                }
                Err(err) => {
                    let msg = archive_undo::sanitize_live_error(ws, &err, cx);
                    fail(ws, fail_title, msg, undo, done, cx);
                }
            }
        });
    })
    .detach();
    cx.notify();
}

#[cfg(test)]
pub(crate) fn test_dispatch_live(
    ws: &mut WingsWorkspace,
    profile: &str,
    method: &'static str,
    params: Value,
    cx: &mut Context<WingsWorkspace>,
) {
    let rpc = ProjectRpc {
        profile: profile.into(),
        method,
        params,
        fail_title: s::DESKTOP_DELETE_FAILED,
        undo: local::Undo::default(),
        done: None,
    };
    dispatch_live(ws, rpc, cx);
}

#[cfg(test)]
#[path = "project_crud_tests.rs"]
mod tests;
