//! Moves a chat to another working folder: Desktop's `session.cwd.set` on an
//! open chat and `session.workspace.move` on a sidebar row.
//!
//! An open chat already holds its revision fence. An unopened row is attached
//! first to learn one (`session.resume` -> `session.mutate` -> `session.detach`).
use std::collections::HashSet;

use gpui::{App, BorrowAppContext, Context, Global, WeakEntity, Window, WindowHandle};
use serde_json::{Value, json};
use wings_i18n::generated::strings as s;
use wings_protocol::core::Phase;
use wings_protocol::core::workspace_move::{
    WorkspaceFence, WorkspaceMoveBlock, WorkspaceMoveError, WorkspaceMoved, WorkspaceMoves,
    WorkspaceTarget, clean_workspace_cwd,
};
use wings_shell::model::ToastTone;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::live_project_rows::subagent_delegate_sync::sanitize_session_id;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::sounds_glue::{ResumeFence, parse_resume_fence};
use crate::workspace_mutations::norm_profile;

#[cfg(test)]
#[path = "workspace_move_glue_tests.rs"]
mod tests;

type C<'a> = Context<'a, WingsWorkspace>;
type Reply = async_channel::Receiver<Result<Value, String>>;

const LOST_REPLY: &str = "Disconnected before reply; outcome unknown";
const CHANGED: &str = "The chat changed. Reopen it and try again.";
const UNKNOWN: &str = "The outcome is unknown. Check the refreshed chat before retrying.";

#[derive(Default)]
struct MoveState {
    moves: WorkspaceMoves,
    /// `(connection generation, profile, requested session)` of running moves.
    active: HashSet<(u64, String, String)>,
}

impl Global for MoveState {}

/// One move, from the user's action to its settled reply.
#[derive(Clone)]
struct Flight {
    generation: u64,
    slot: u64,
    profile: String,
    /// The id the user acted on; the owner may answer with its canonical id.
    requested: String,
    title: &'static str,
}

impl Flight {
    fn key(&self) -> (u64, String, String) {
        (
            self.generation,
            self.profile.clone(),
            self.requested.clone(),
        )
    }
    /// Claims this chat; `false` while an earlier move of it still runs.
    fn begin(&self, cx: &mut C<'_>) -> bool {
        cx.update_default_global::<MoveState, _>(|state, _| {
            state.active.retain(|(g, _, _)| *g == self.generation);
            state.active.insert(self.key())
        })
    }
    fn end(&self, app: &mut App) {
        app.update_default_global::<MoveState, _>(|state, _| state.active.remove(&self.key()));
    }
}

async fn reply_status(rx: Reply) -> (Result<Value, String>, bool) {
    match rx.recv().await {
        Ok(result) => (result, true),
        Err(_) => (Err(LOST_REPLY.into()), false),
    }
}

async fn reply(rx: Reply) -> Result<Value, String> {
    reply_status(rx).await.0
}

fn slot_online(slot: u64, profile: &str, app: &App) -> bool {
    app.try_global::<Pcg>()
        .is_some_and(|g| g.0.workspace_slot_online(slot, profile))
}

fn is_stale_origin(weak: &WeakEntity<WingsWorkspace>, flight: &Flight, app: &App) -> bool {
    weak.upgrade().is_some_and(|entity| {
        let ws = entity.read(app);
        ws.live.connection_generation != flight.generation || !ws.is_live_mode()
    })
}

fn pinned_view(ws: &WingsWorkspace) -> Option<u64> {
    if !ws.live.multi_window_pinned {
        return None;
    }
    ws.live
        .last_timeline_rev
        .map(|(v, _, _)| v)
        .or_else(|| displayed_view_id(ws))
}

impl WingsWorkspace {
    /// Moves the open chat `view_id` to `cwd` (Desktop's "Change working
    /// directory"). Returns whether a move was sent.
    pub fn change_session_cwd(
        &mut self,
        view_id: u64,
        cwd: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return false;
        }
        let target_online = {
            let client = &cx.global::<Pcg>().0;
            client
                .tabs
                .iter()
                .find(|t| t.view_id == view_id)
                .map_or(client.phase == Phase::Online, |t| {
                    client.phase_for(t) == Phase::Online
                })
        };
        if !target_online {
            return false;
        }
        match cx.global::<Pcg>().0.workspace_target(view_id) {
            Ok(target) => {
                let title = s::DESKTOP_CWD_CHANGE_FAILED;
                self.move_open_chat(&target, cwd, title, cx)
            }
            Err(block) => push_block(self, s::DESKTOP_CWD_CHANGE_FAILED, block, cx),
        }
    }

    /// Moves the chat `session_id` of `profile` to `cwd`, open or not. Returns
    /// whether a request was sent.
    pub fn move_session_workspace(
        &mut self,
        profile: &str,
        session_id: &str,
        cwd: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return false;
        }
        let title = s::SIDEBAR_PROJECTS_MOVE_FAILED;
        let profile = norm_profile(profile).to_owned();
        let Some(slot) = cx
            .global::<Pcg>()
            .0
            .workspace_slot(&profile)
            .filter(|&slot| cx.global::<Pcg>().0.workspace_slot_online(slot, &profile))
        else {
            return false;
        };
        let (Some(sid), Some(folder)) = (sanitize_session_id(session_id), clean_workspace_cwd(cwd))
        else {
            return push_block(self, title, WorkspaceMoveBlock::InvalidFolder, cx);
        };
        let client = &cx.global::<Pcg>().0;
        let open = client
            .tabs
            .iter()
            .find(|t| norm_profile(&t.profile) == profile && t.owns_session(sid))
            .map(|t| client.workspace_target(t.view_id));
        match open {
            Some(Ok(target)) => self.move_open_chat(&target, folder, title, cx),
            Some(Err(WorkspaceMoveBlock::Busy)) => {
                push_block(self, title, WorkspaceMoveBlock::Busy, cx)
            }
            // Not open, or open but detached: attach just long enough to move it.
            _ => {
                let flight = Flight {
                    generation: self.live.connection_generation,
                    slot,
                    profile,
                    requested: sid.to_owned(),
                    title,
                };
                self.move_stored_chat(flight, folder.to_owned(), cx)
            }
        }
    }

    fn move_open_chat(
        &mut self,
        target: &WorkspaceTarget,
        cwd: &str,
        title: &'static str,
        cx: &mut C<'_>,
    ) -> bool {
        let flight = Flight {
            generation: self.live.connection_generation,
            slot: target.slot(),
            profile: target.profile().to_owned(),
            requested: target.session().to_owned(),
            title,
        };
        if !flight.begin(cx) {
            return false;
        }
        let sent = cx.update_default_global::<MoveState, _>(|state, cx| {
            cx.update_global::<Pcg, _>(|g, _| g.0.move_workspace(&mut state.moves, target, cwd))
        });
        let rx = match sent {
            Ok(rx) => rx,
            Err(block) => {
                flight.end(cx);
                return push_block(self, title, block, cx);
            }
        };
        let owner = target.session().to_owned();
        cx.spawn(async move |weak, cx| {
            let result = reply(rx).await;
            cx.update(|app| {
                finish(&weak, &flight, &owner, &result, app);
            });
        })
        .detach();
        true
    }

    fn move_stored_chat(&mut self, flight: Flight, cwd: String, cx: &mut C<'_>) -> bool {
        if !flight.begin(cx) {
            return false;
        }
        let params = json!({
            "session_id": flight.requested, "defer_history": true, "omit_messages": true,
        });
        let Some(rx) = cx.update_global::<Pcg, _>(|g, _| {
            g.0.workspace_slot_rpc(flight.slot, &flight.profile, "session.resume", params)
        }) else {
            flight.end(cx);
            return false;
        };
        cx.spawn(async move |weak, cx| {
            let resumed = reply(rx).await;
            let next = cx.update(|app| {
                if is_stale_origin(&weak, &flight, app) {
                    flight.end(app);
                    return None;
                }
                let sent = send_stored(&weak, &flight, &cwd, resumed, app);
                if sent.is_none() {
                    flight.end(app);
                }
                sent
            });
            let Some((fence, rx)) = next else {
                return;
            };
            let (result, received) = reply_status(rx).await;
            cx.update(|app| {
                if received {
                    detach_unopened(&weak, &flight, &fence, app);
                }
                finish(&weak, &flight, &fence.owner_id, &result, app);
            });
        })
        .detach();
        true
    }
}

/// Sends the mutation on the originating agent slot with the fence the attach returned.
fn send_stored(
    weak: &WeakEntity<WingsWorkspace>,
    flight: &Flight,
    cwd: &str,
    resumed: Result<Value, String>,
    app: &mut App,
) -> Option<(ResumeFence, Reply)> {
    if !slot_online(flight.slot, &flight.profile, app) {
        return None;
    }
    let fence = match resumed
        .and_then(|v| parse_resume_fence(&v, &flight.requested).map_err(str::to_owned))
    {
        Ok(fence) => fence,
        Err(err) => {
            let _ = weak.update(app, |ws, cx| {
                let detail = ws.sanitize_toast_err(&err, cx);
                ws.push_toast(flight.title, detail, ToastTone::Warning);
                cx.notify();
            });
            return None;
        }
    };
    let cas = WorkspaceFence {
        session: fence.owner_id.clone(),
        revision: fence.revision,
        generation: fence.execution_generation,
    };
    let params = app.update_default_global::<MoveState, _>(|state, _| {
        state.moves.request(&flight.profile, &cas, cwd)
    });
    let rx = app.update_global::<Pcg, _>(|g, _| {
        g.0.workspace_slot_rpc(flight.slot, &flight.profile, "session.mutate", params)
    })?;
    Some((fence, rx))
}

/// Releases the temporary attach on the originating slot unless a live tab owns it.
fn detach_unopened(
    weak: &WeakEntity<WingsWorkspace>,
    flight: &Flight,
    fence: &ResumeFence,
    app: &mut App,
) {
    let Some(subscription) = fence.subscription_id.as_deref() else {
        return;
    };
    if is_stale_origin(weak, flight, app) || !slot_online(flight.slot, &flight.profile, app) {
        return;
    }
    let owned = app.global::<Pcg>().0.workspace_subscription_owned(
        flight.slot,
        &flight.profile,
        &fence.owner_id,
        &flight.requested,
        subscription,
    );
    if !owned {
        let params = json!({"session_id": fence.owner_id, "subscription_id": subscription});
        app.update_global::<Pcg, _>(|g, _| {
            let _ =
                g.0.workspace_slot_rpc(flight.slot, &flight.profile, "session.detach", params);
        });
    }
}

fn finish(
    weak: &WeakEntity<WingsWorkspace>,
    flight: &Flight,
    owner: &str,
    result: &Result<Value, String>,
    app: &mut App,
) {
    flight.end(app);
    app.update_default_global::<MoveState, _>(|state, _| {
        state.moves.settle(&flight.profile, owner, result);
    });
    if is_stale_origin(weak, flight, app) || !slot_online(flight.slot, &flight.profile, app) {
        return;
    }
    match result {
        Ok(v) => {
            let moved = app.update_global::<Pcg, _>(|g, _| {
                g.0.apply_workspace_receipt(&flight.profile, owner, v)
            });
            if let Some(moved) = moved {
                repaint_all(flight, owner, &moved, app);
            } else {
                let _ = weak.update(app, |ws, cx| {
                    ws.push_toast(
                        flight.title,
                        Some(s::ERRORS_GENERIC_FAILURE.to_owned()),
                        ToastTone::Warning,
                    );
                    cx.notify();
                });
            }
        }
        Err(err) => {
            let _ = weak.update(app, |ws, cx| {
                let detail = match WorkspaceMoveError::read(err) {
                    WorkspaceMoveError::Busy => Some(s::SIDEBAR_PROJECTS_MOVE_BUSY.to_owned()),
                    WorkspaceMoveError::Changed => Some(CHANGED.to_owned()),
                    WorkspaceMoveError::Unknown => Some(UNKNOWN.to_owned()),
                    WorkspaceMoveError::Unsupported | WorkspaceMoveError::Refused(_) => {
                        ws.sanitize_toast_err(err, cx)
                    }
                };
                ws.push_toast(flight.title, detail, ToastTone::Warning);
                cx.notify();
            });
        }
    }
}

/// Refreshes the shared list (when on the moved profile) and every open live window.
fn repaint_all(flight: &Flight, owner: &str, moved: &WorkspaceMoved, app: &mut App) {
    let own = norm_profile(&flight.profile);
    let stored_ids: Vec<String> = app
        .try_global::<Pcg>()
        .map(|g| {
            g.0.tabs
                .iter()
                .filter(|t| {
                    norm_profile(&t.profile) == own
                        && t.chat.id == owner
                        && !t.chat.stored.is_empty()
                })
                .map(|t| t.chat.stored.clone())
                .collect()
        })
        .unwrap_or_default();
    if app.has_global::<Pcg>() {
        app.update_global::<Pcg, _>(|g, _| {
            if g.0.phase == Phase::Online
                && g.0.agent_slot() == flight.slot
                && norm_profile(g.0.profile()) == own
            {
                g.0.list(false);
            }
        });
    }
    let handles: Vec<WindowHandle<WingsWorkspace>> = app
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .collect();
    let multi = handles
        .iter()
        .filter(|h| h.read(app).is_ok_and(WingsWorkspace::is_live_mode))
        .count()
        > 1;
    for handle in handles {
        let _ = handle.update(app, |ws, win, cx| {
            if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
                return;
            }
            if multi {
                ws.live.multi_window_pinned = true;
            }
            repaint_window(ws, flight, owner, &stored_ids, moved, win, cx);
        });
    }
}

/// Repaints the moved row and status bar for one window, preserving its pinned view,
/// then re-reads the project tree when that window is on the moved agent slot.
fn repaint_window(
    ws: &mut WingsWorkspace,
    flight: &Flight,
    owner: &str,
    stored_ids: &[String],
    moved: &WorkspaceMoved,
    window: &mut Window,
    cx: &mut C<'_>,
) {
    let own = norm_profile(&flight.profile);
    let matches_row = |id: &str| {
        id == owner || id == flight.requested || stored_ids.iter().any(|stored| stored == id)
    };
    for ((profile, _), rows) in &mut ws.live.cached_project_sessions {
        if norm_profile(profile) != own {
            continue;
        }
        for row in rows.iter_mut().filter(|r| matches_row(&r.id)) {
            row.cwd = Some(moved.cwd.clone());
            row.git_branch.clone_from(&moved.branch);
        }
    }
    ws.live
        .fetched_project_sessions
        .retain(|(profile, _)| norm_profile(profile) != own);
    let pinned = pinned_view(ws);
    let guarded = cx.update_global::<Pcg, _>(|g, _| focus_displayed_view_guard(&mut g.0, pinned));
    let saved = guarded.and_then(|(_, prev)| prev);
    if guarded.is_some() && moved.branch.is_none() {
        let clear = {
            let client = &cx.global::<Pcg>().0;
            client.tabs.get(client.selected).is_some_and(|t| {
                norm_profile(&t.profile) == own
                    && t.chat.branch.is_none()
                    && (t.chat.id == owner
                        || (t.chat.id.is_empty() && t.owns_session(&flight.requested)))
                    && (t.chat.id.is_empty() || t.chat.cwd.as_deref() == Some(moved.cwd.as_str()))
            })
        };
        if clear {
            ws.shell.status_bar.branch = None;
        }
    }
    ws.project_client_now(cx);
    ws.sync_status_bar(cx);
    let same_slot = cx.global::<Pcg>().0.agent_slot() == flight.slot;
    if same_slot {
        ws.refresh_profile_sidecars(&flight.profile, window, cx);
    } else {
        ws.live.fetched_profiles.retain(|p| norm_profile(p) != own);
    }
    if saved.is_some() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, saved));
    }
    cx.notify();
}

/// Explains a move that was never sent. Always returns `false`.
fn push_block(
    ws: &mut WingsWorkspace,
    title: &str,
    block: WorkspaceMoveBlock,
    cx: &mut C<'_>,
) -> bool {
    let detail = match block {
        WorkspaceMoveBlock::Busy => s::SIDEBAR_PROJECTS_MOVE_BUSY,
        WorkspaceMoveBlock::Unavailable => CHANGED,
        WorkspaceMoveBlock::InvalidFolder => s::ERRORS_GENERIC_FAILURE,
    };
    ws.push_toast(title, Some(detail.to_owned()), ToastTone::Warning);
    cx.notify();
    false
}
