//! Host wiring for above-composer status-stack controls (`L7`):
//! - `Client::stop_background_process` (`process.kill`)
//! - `Client::dismiss_background_process` (local hide for non-running rows)
//! - `Client::dismiss_preview_artifact` (local hide for preview rows)
//! - `Client::refresh_session_control` (`session.control.read`, triggered on stack expand)
//! - `Client::run_session_control_action` (`session.control`), which also orders the replies
//! - Forwarding of encoded teammate-wait actions to [`crate::teammate_waits_glue`]
//!
//! Every live lookup and mutation resolves this window's own `displayed_view_id` via
//! `focus_displayed_view_guard` / `restore_view_guard` so pinned secondary windows never
//! mutate or query another window's `client.selected` tab.

use gpui::{BorrowAppContext, Context, Window};
use serde_json::Value;
use wings_composer::model::ComposerAction;
use wings_protocol::core::status_stack::{BackgroundState, StatusStack};
use wings_protocol::core::{Client, Phase, Tab};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::{focus_displayed_view_guard, restore_view_guard};
use crate::workspace::draft_store::displayed_view_id;
use crate::workspace::{ConnectionMode, WingsWorkspace};

type C<'a> = Context<'a, WingsWorkspace>;

/// Every action a click may send. Dialog saves (`goal.edit`, `subgoal.add`) take their own path.
const ALLOWED_CONTROL_ACTIONS: [&str; 12] = [
    "goal.pause",
    "goal.resume",
    "goal.unwait",
    "goal.clear",
    "subgoal.remove",
    "subgoal.clear",
    "loop.pause",
    "loop.resume",
    "loop.stop",
    "heartbeat.pause",
    "heartbeat.resume",
    "heartbeat.clear",
];

fn restore_guard(prev: Option<u64>, cx: &mut C<'_>) {
    if prev.is_some() && cx.has_global::<Pcg>() {
        cx.update_global::<Pcg, _>(|g, _| restore_view_guard(&mut g.0, prev));
    }
}

fn tab_accepts_rpc(client: &Client, tab: &Tab) -> bool {
    client.phase_for(tab) == Phase::Online
        && !tab.chat.id.is_empty()
        && !client.opening_tab(tab.view_id)
        && !tab.retry
}

fn tab_stack_visible(client: &Client, tab: &Tab) -> bool {
    !matches!(client.phase_for(tab), Phase::Lost | Phase::Connecting)
}

fn control_target_present(stack: &StatusStack, action: &str) -> bool {
    let Some(snap) = stack.control.snapshot.as_ref() else {
        return false;
    };
    match action.split_once('.').map(|(kind, _)| kind) {
        Some("goal" | "subgoal") => snap.goal.is_some(),
        Some("loop") => snap.loop_ctl.is_some(),
        Some("heartbeat") => snap.heartbeat.is_some(),
        _ => false,
    }
}

fn with_displayed_mut(
    ws: &mut WingsWorkspace,
    require_connected: bool,
    project_on_change: bool,
    cx: &mut C<'_>,
    f: impl FnOnce(&mut Client, usize, u64) -> bool,
) -> bool {
    if !ws.is_live_mode()
        || !cx.has_global::<Pcg>()
        || (require_connected && ws.connection_mode != ConnectionMode::Connected)
    {
        return false;
    }
    let displayed = displayed_view_id(ws);
    let Some((prev, changed)) = cx.update_global::<Pcg, _>(|g, _| {
        let client = &mut g.0;
        let (idx, prev) = focus_displayed_view_guard(client, displayed)?;
        let Some(view_id) = client.tabs.get(idx).map(|t| t.view_id) else {
            restore_view_guard(client, prev);
            return None;
        };
        let changed = f(client, idx, view_id);
        if !changed {
            restore_view_guard(client, prev);
            return Some((None, false));
        }
        Some((prev, true))
    }) else {
        return false;
    };
    if changed {
        if project_on_change {
            ws.project_client_now(cx);
        }
        restore_guard(prev, cx);
        cx.notify();
    }
    changed
}

fn refresh_control_on_tab(client: &mut Client, idx: usize) {
    if let Some(tab) = client.tabs.get(idx)
        && tab_accepts_rpc(client, tab)
    {
        client.refresh_session_control(tab.view_id);
    }
}

fn toggle_status_stack_and_refresh(ws: &mut WingsWorkspace, cx: &mut C<'_>) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        crate::status_stack_glue::toggle_stack(ws, cx);
        return;
    }
    let displayed = displayed_view_id(ws);
    let focused =
        cx.update_global::<Pcg, _>(|g, _| focus_displayed_view_guard(&mut g.0, displayed));
    let Some((idx, prev)) = focused else {
        // Bound view was closed: toggle local disclosure without probing another window's tab.
        if ws
            .workspace
            .composer
            .apply_action(ComposerAction::ToggleStatusStack)
        {
            cx.notify();
        }
        return;
    };
    let view_id = cx
        .try_global::<Pcg>()
        .and_then(|g| g.0.tabs.get(idx).map(|t| t.view_id));
    crate::status_stack_glue::toggle_stack(ws, cx);
    let should_refresh = ws.workspace.composer.status_stack_expanded
        && ws.connection_mode == ConnectionMode::Connected
        && cx.has_global::<Pcg>();
    if should_refresh && let Some(vid) = view_id {
        cx.update_global::<Pcg, _>(|g, _| {
            if let Some(ix) = g.0.index_of(vid) {
                refresh_control_on_tab(&mut g.0, ix);
            }
        });
    }
    restore_guard(prev, cx);
}

fn stop_bg(ws: &mut WingsWorkspace, process_id: &str, cx: &mut C<'_>) {
    let pid = process_id.trim();
    if pid.is_empty() {
        return;
    }
    let _ = with_displayed_mut(ws, true, true, cx, |client, idx, view_id| {
        let Some(tab) = client.tabs.get(idx) else {
            return false;
        };
        let stack = &tab.chat.status_stack;
        let in_live = stack
            .background
            .iter()
            .any(|p| p.id == pid && p.state == BackgroundState::Running);
        let in_held = !in_live
            && matches!(
                client.pending_background_for_tab(tab, std::time::Instant::now()),
                wings_protocol::core::status_stack::PendingBackground::Held(rows)
                    if rows.iter().any(|p| p.id == pid && p.state == BackgroundState::Running)
            );
        let owns_running = tab_accepts_rpc(client, tab)
            && !stack.dismissed_background.contains(pid)
            && (in_live || in_held);
        if !owns_running {
            return false;
        }
        client.stop_background_process(view_id, pid);
        true
    });
}

fn dismiss_bg(ws: &mut WingsWorkspace, process_id: &str, cx: &mut C<'_>) {
    let pid = process_id.trim();
    if pid.is_empty() {
        return;
    }
    let _ = with_displayed_mut(ws, false, true, cx, |client, idx, view_id| {
        let Some(tab) = client.tabs.get(idx) else {
            return false;
        };
        let stack = &tab.chat.status_stack;
        let owns_finished = tab_stack_visible(client, tab)
            && !stack.dismissed_background.contains(pid)
            && stack
                .background
                .iter()
                .any(|p| p.id == pid && p.state != BackgroundState::Running);
        if !owns_finished {
            return false;
        }
        client.dismiss_background_process(view_id, pid);
        true
    });
}

fn dismiss_preview(ws: &mut WingsWorkspace, preview_id: &str, cx: &mut C<'_>) {
    let pid = preview_id.trim();
    if pid.is_empty() {
        return;
    }
    let _ = with_displayed_mut(ws, false, true, cx, |client, idx, view_id| {
        let Some(tab) = client.tabs.get(idx) else {
            return false;
        };
        let stack = &tab.chat.status_stack;
        let owns_preview = tab_stack_visible(client, tab)
            && !stack.dismissed_previews.contains(pid)
            && stack.previews.iter().any(|p| p.id == pid);
        if !owns_preview {
            return false;
        }
        client.dismiss_preview_artifact(view_id, pid);
        true
    });
}

/// Sends one goal, loop or heartbeat action for the displayed chat. The client refuses a second
/// action while one is unanswered.
pub(crate) fn run_control(ws: &mut WingsWorkspace, action: &str, args: Value, cx: &mut C<'_>) {
    if !ALLOWED_CONTROL_ACTIONS.contains(&action) {
        return;
    }
    let _ = with_displayed_mut(ws, true, true, cx, |client, idx, view_id| {
        let ready = client.tabs.get(idx).is_some_and(|tab| {
            tab_accepts_rpc(client, tab) && control_target_present(&tab.chat.status_stack, action)
        });
        ready && client.run_session_control_action(view_id, action, args)
    });
}

impl WingsWorkspace {
    /// Handles `ComposerAction::ToggleStatusStack` (delegating to `status_stack_glue`
    /// under a `displayed_view_id` focus guard and refreshing `session.control` on expand),
    /// encoded status-stack row controls, and encoded teammate-wait actions.
    ///
    /// Returns `true` when `action` was consumed and `false` for all unrelated actions.
    pub fn handle_status_stack_control_action(
        &mut self,
        action: &ComposerAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let ComposerAction::Status(action) = action {
            crate::status_card::handle(self, action.clone(), window, cx);
            return true;
        }
        if matches!(action, ComposerAction::ToggleStatusStack) {
            toggle_status_stack_and_refresh(self, cx);
            return true;
        }
        if !action.is_status_stack_or_wait_action() {
            return false;
        }
        if let Some(pid) = action.decode_encoded_payload(ComposerAction::STATUS_STOP_BG) {
            stop_bg(self, pid, cx);
        } else if let Some(pid) = action.decode_encoded_payload(ComposerAction::STATUS_OPEN_BG) {
            if let Some(window) = window {
                crate::right_panel::terminal::agent::open_process(self, pid, window, cx);
            }
        } else if let Some(pid) = action.decode_encoded_payload(ComposerAction::STATUS_DISMISS_BG) {
            dismiss_bg(self, pid, cx);
        } else if let Some(pid) =
            action.decode_encoded_payload(ComposerAction::STATUS_DISMISS_PREVIEW)
        {
            dismiss_preview(self, pid, cx);
        } else if let Some(ctl) =
            action.decode_encoded_payload(ComposerAction::STATUS_SESSION_CONTROL)
        {
            run_control(self, ctl, Value::Null, cx);
        } else {
            let _ = self.handle_teammate_wait_action(action, window, cx);
        }
        true
    }
}

#[cfg(test)]
#[path = "status_stack_controls_glue_tests.rs"]
mod tests;
