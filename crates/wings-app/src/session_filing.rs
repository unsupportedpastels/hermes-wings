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

fn resolve_project_fallback_cwd(
    ws: &WingsWorkspace,
    profile: &str,
    project_id: &str,
) -> Option<String> {
    let want_prof = norm_profile(profile);
    let pick = |projects: &[wings_protocol::sidebar_model::PortalProject]| {
        projects.iter().find(|p| p.id == project_id).and_then(|p| {
            p.primary_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    p.folders
                        .as_deref()?
                        .iter()
                        .map(String::as_str)
                        .map(str::trim)
                        .find(|s| !s.is_empty())
                })
                .map(str::to_owned)
        })
    };
    for (k, projects) in &ws.live.cached_projects {
        if norm_profile(k) == want_prof
            && let Some(cwd) = pick(projects)
        {
            return Some(cwd);
        }
    }
    if wings_protocol::remote_owner::is_remote(want_prof) {
        return None;
    }
    let mut keys: Vec<&str> = ws.live.cached_projects.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys.into_iter()
        .filter(|k| !wings_protocol::remote_owner::is_remote(k))
        .find_map(|k| ws.live.cached_projects.get(k).and_then(|ps| pick(ps)))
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
        let _ = weak.update(cx, |ws, cx| {
            if ws.live.connection_generation == gen_id && ws.is_live_mode() {
                settle(ws, &mv, before, res, cx);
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
    cx: &mut C<'_>,
) {
    let folder = |ws: &WingsWorkspace| {
        mv.project
            .as_deref()
            .and_then(|pid| resolve_project_fallback_cwd(ws, &mv.profile, pid))
    };
    let reason = match res {
        Ok(MovePatchOutcome::Updated) => return announce(ws, mv, cx),
        Ok(MovePatchOutcome::UpdatedWithoutMembership) => match folder(ws) {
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
            if let Some(cwd) = folder(ws)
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
