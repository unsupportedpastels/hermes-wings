//! Files a chat into a project: shown at once, confirmed by the server, undone on failure.

use gpui::{BorrowAppContext, Context};
use serde_json::json;
use wings_i18n::generated::strings as s;
use wings_shell::model::ToastTone as Tone;

use super::{MovePatchOutcome, patch_project_membership};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_rest::SessionMutationError;
use crate::project_rpcs_ext::reproject;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::{MOVE_PROJECT_FAILED, archive_undo};
use crate::workspace_mutations::group_chat_dialog::format_i18n_1;
use crate::workspace_mutations::norm_profile;

type C<'a> = Context<'a, WingsWorkspace>;

/// One chat's move. `project` is `None` to take it out of its project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Move {
    pub(crate) profile: String,
    pub(crate) session: String,
    pub(crate) project: Option<String>,
    /// Say where the chat went once the server agrees.
    pub(crate) announce: bool,
}

/// Where the chat was filed before a move was shown.
struct Before {
    extras: Option<Option<String>>,
    rows: Vec<((String, String), Option<String>)>,
    listed_in: Vec<(String, String, usize)>,
}

fn folder(project: &wings_protocol::sidebar_model::PortalProject) -> Option<String> {
    project
        .primary_path
        .iter()
        .chain(project.folders.iter().flatten())
        .map(|p| p.trim())
        .find(|p| !p.is_empty())
        .map(str::to_owned)
}

// The project id is unique only on its owner. Never borrow another agent's folder.
fn cached_folder(ws: &WingsWorkspace, mv: &Move) -> Option<String> {
    let id = mv.project.as_deref()?;
    super::super::project_crud::local::find(ws, &mv.profile, id).and_then(folder)
}

/// Shows `mv` in the cached rows. Bucketing follows each row's `project_id`.
fn show(ws: &mut WingsWorkspace, mv: &Move, cx: &mut C<'_>) -> Before {
    // Blank means "in no project"; absent would fall back to the project's own list.
    let next = Some(mv.project.clone().unwrap_or_default());
    let own = |p: &str| norm_profile(p) == mv.profile;
    let mut before = Before {
        extras: None,
        rows: Vec::new(),
        listed_in: Vec::new(),
    };
    if cx
        .try_global::<Pcg>()
        .is_some_and(|g| own(g.0.profile()) && g.0.sessions.iter().any(|x| x.id == mv.session))
    {
        cx.update_global::<Pcg, _>(|g, _| {
            let extras = g.0.session_extras.entry(mv.session.clone()).or_default();
            before.extras = Some(std::mem::replace(&mut extras.project_id, next.clone()));
        });
    }
    for (key, rows) in &mut ws.live.cached_project_sessions {
        if let Some(row) = rows.iter_mut().find(|r| own(&key.0) && r.id == mv.session) {
            let old = std::mem::replace(&mut row.project_id, next.clone());
            before.rows.push((key.clone(), old));
        }
    }
    for (key, projects) in &mut ws.live.cached_projects {
        if !own(key) {
            continue;
        }
        for p in projects {
            let here = p.session_ids.iter().position(|id| *id == mv.session);
            let goes_here = mv.project.as_deref() == Some(p.id.as_str());
            if let Some(at) = here.filter(|_| !goes_here) {
                p.session_ids.remove(at);
                p.session_count = p.session_count.map(|n| n.saturating_sub(1));
                before.listed_in.push((key.clone(), p.id.clone(), at));
            } else if goes_here && here.is_none() {
                p.session_ids.push(mv.session.clone());
                p.session_count = p.session_count.map(|n| n + 1);
            }
        }
    }
    reproject(ws, cx);
    before
}

fn take_back(ws: &mut WingsWorkspace, mv: &Move, before: Before, cx: &mut C<'_>) {
    if let Some(old) = before.extras {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(extras) = g.0.session_extras.get_mut(&mv.session) {
                extras.project_id = old;
            }
        });
    }
    for (key, old) in before.rows {
        let rows = ws.live.cached_project_sessions.get_mut(&key);
        if let Some(row) = rows.and_then(|r| r.iter_mut().find(|r| r.id == mv.session)) {
            row.project_id = old;
        }
    }
    for (key, projects) in &mut ws.live.cached_projects {
        if norm_profile(key) != mv.profile {
            continue;
        }
        for p in projects {
            let was = before
                .listed_in
                .iter()
                .find(|(k, id, _)| k == key && *id == p.id);
            if let Some((_, _, at)) = was {
                p.session_ids
                    .insert((*at).min(p.session_ids.len()), mv.session.clone());
                p.session_count = p.session_count.map(|n| n + 1);
            } else if mv.project.as_deref() == Some(p.id.as_str())
                && let Some(at) = p.session_ids.iter().position(|id| *id == mv.session)
            {
                p.session_ids.remove(at);
                p.session_count = p.session_count.map(|n| n.saturating_sub(1));
            }
        }
    }
    reproject(ws, cx);
}

fn announce(ws: &mut WingsWorkspace, mv: &Move, cx: &mut C<'_>) {
    if !mv.announce {
        return;
    }
    let Some(id) = mv.project.as_deref() else {
        return ws.toast(s::RIGHT_SIDEBAR_NO_PROJECT_TITLE, None, Tone::Neutral, cx);
    };
    let name = super::super::project_crud::local::find(ws, &mv.profile, id)
        .map(|p| p.name.clone())
        .or_else(|| ws.resolve_move_target(&mv.session, Some(id)).1)
        .unwrap_or_else(|| id.to_owned());
    let msg = format_i18n_1(
        "sidebar.projects.movedTo",
        "name",
        &name,
        s::SIDEBAR_PROJECTS_MOVE_TO_PROJECT,
    );
    ws.toast(&msg, None, Tone::Success, cx);
}

/// Moves the chat. Older servers without project membership move its folder instead.
pub(crate) fn file_session(ws: &mut WingsWorkspace, mv: Move, cx: &mut C<'_>) {
    let Some(http) = crate::remote_chats::client_of(ws, &mv.profile) else {
        let m = Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into());
        return ws.toast(MOVE_PROJECT_FAILED, m, Tone::Warning, cx);
    };
    let mv = Move {
        profile: norm_profile(&mv.profile).to_owned(),
        ..mv
    };
    let gen_id = ws.live.connection_generation;
    let membership = match &mv.project {
        Some(pid) => json!({ "state": "assigned", "project_id": pid }),
        None => json!({ "state": "detached" }),
    };
    let before = show(ws, &mv, cx);
    let (tx, rx) = async_channel::bounded(1);
    let (profile, session) = (mv.profile.clone(), mv.session.clone());
    let spawned = std::thread::Builder::new()
        .name("wings-session-move".into())
        .spawn(move || {
            let res = patch_project_membership(&http, &profile, &session, membership);
            let _ = tx.send_blocking(res);
        });
    if spawned.is_err() {
        take_back(ws, &mv, before, cx);
        let m = Some(s::ERRORS_GENERIC_FAILURE.into());
        return ws.toast(MOVE_PROJECT_FAILED, m, Tone::Warning, cx);
    }
    cx.spawn(async move |weak, cx| {
        let res = rx.recv().await.unwrap_or_else(|_| {
            Err(SessionMutationError::Failed(
                s::ERRORS_GENERIC_FAILURE.into(),
            ))
        });
        let current =
            |ws: &WingsWorkspace| ws.live.connection_generation == gen_id && ws.is_live_mode();
        let lookup = weak
            .update(cx, |ws, cx| {
                let id = mv.project.as_deref()?;
                if !current(ws)
                    || !matches!(
                        res,
                        Ok(MovePatchOutcome::UpdatedWithoutMembership
                            | MovePatchOutcome::Unsupported(_))
                    )
                    || cached_folder(ws, &mv).is_some()
                {
                    return None;
                }
                let client = &cx.try_global::<Pcg>()?.0;
                client.gateway_url()?;
                let params = json!({"id":id,"profile":mv.profile});
                Some(cx.update_global::<Pcg, _>(|g, _| {
                    if wings_protocol::remote_owner::is_remote(&mv.profile) {
                        g.0.owned_rpc(&mv.profile, "projects.get", params)
                    } else {
                        g.0.project_rpc(Some(&mv.profile), "projects.get", params)
                    }
                }))
            })
            .ok()
            .flatten();
        let mut fetched = None;
        if let Some(reply) = &lookup
            && let Ok(Ok(value)) = reply.recv().await
            && let Ok(project) = wings_protocol::sidebar_model::PortalProject::parse_single_result(
                &value,
                &mv.profile,
            )
            && Some(&project.id) == mv.project.as_ref()
            && project.profile.as_deref() == Some(mv.profile.as_str())
        {
            fetched = folder(&project);
        }
        let _ = weak.update(cx, |ws, cx| {
            if current(ws) {
                let cwd = cached_folder(ws, &mv).or(fetched);
                settle(ws, &mv, before, res, cwd, cx);
            }
            if lookup.is_some() && wings_protocol::remote_owner::is_remote(&mv.profile) {
                crate::remote_chats::release(cx);
            }
        });
    })
    .detach();
    cx.notify();
}

fn settle(
    ws: &mut WingsWorkspace,
    mv: &Move,
    before: Before,
    res: Result<MovePatchOutcome, SessionMutationError>,
    cwd: Option<String>,
    cx: &mut C<'_>,
) {
    let reason = match res {
        Ok(MovePatchOutcome::Updated) => return announce(ws, mv, cx),
        Ok(MovePatchOutcome::UpdatedWithoutMembership) => match cwd {
            None => return announce(ws, mv, cx),
            Some(cwd) => {
                take_back(ws, mv, before, cx);
                let toasts = ws.shell.toasts.len();
                if ws.move_session_workspace(&mv.profile, &mv.session, &cwd, cx)
                    || ws.shell.toasts.len() != toasts
                {
                    return;
                }
                Some(s::NOTIFICATIONS_ERRORS_GATEWAY_NOT_CONNECTED.into())
            }
        },
        Ok(MovePatchOutcome::Unsupported(reason)) => {
            take_back(ws, mv, before, cx);
            let toasts = ws.shell.toasts.len();
            if let Some(cwd) = cwd
                && (ws.move_session_workspace(&mv.profile, &mv.session, &cwd, cx)
                    || ws.shell.toasts.len() != toasts)
            {
                return;
            }
            archive_undo::sanitize_live_error(ws, &reason, cx)
        }
        Err(err) => {
            take_back(ws, mv, before, cx);
            archive_undo::archive_error_text(ws, &err, cx)
        }
    };
    ws.toast(MOVE_PROJECT_FAILED, reason, Tone::Warning, cx);
}
