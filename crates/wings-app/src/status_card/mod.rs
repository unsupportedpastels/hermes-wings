//! The status stack above the composer: goal, loop and heartbeat dialogs, the git strip, copy
//! feedback and the countdown clock.
//!
//! What this costs the gateway, per chat:
//! - goal, loop and heartbeat state: one `session.control.read` when the chat opens and one per
//!   reconnect; afterwards the gateway pushes changes;
//! - git: see [`git`].
//!
//! Nothing here runs on a network timer. The clock only repaints a visible countdown.

pub(crate) mod dialogs;
mod dialogs_view;
pub(crate) mod git;
pub(crate) mod worktree;
mod worktree_view;

use std::collections::HashMap;
use std::time::Duration;

use gpui::{BorrowAppContext, ClipboardItem, Context, Subscription, Task, Window};
use wings_composer::model::{ComposerAction, StatusAction, shows_countdown};
use wings_protocol::core::{Phase, Tab};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::right_panel;
use crate::workspace::WingsWorkspace as Ws;
use crate::workspace::draft_store::{self, displayed_view_id};
use crate::workspace_actions::browser_pane;

pub(crate) use dialogs_view::attach;

type Cx<'a> = Context<'a, Ws>;

/// How long a copy button shows its check mark.
const COPIED_FOR: Duration = Duration::from_millis(1_500);
const COUNTDOWN_TICK: Duration = Duration::from_secs(1);
/// A goal turns stale after hours, so its age needs no finer clock.
const AGE_TICK: Duration = Duration::from_secs(60);

/// Per-window state of the status stack.
#[derive(Default)]
pub(crate) struct StatusCard {
    /// The open dialog of each chat, by view. It outlives a dropped connection.
    pub(crate) dialogs: HashMap<u64, dialogs::Dialog>,
    next_draft: u64,
    git: git::Shown,
    shown_view: Option<u64>,
    clock: Option<Task<()>>,
    copied: Option<Task<()>>,
    git_updates: Option<Subscription>,
    pub(crate) bg_sync: crate::status_stack_glue::bg_sync::State,
}

impl StatusCard {
    /// Whether a dialog of the chat on screen is open.
    pub(crate) fn is_asking(&self, ws: &Ws) -> bool {
        let view = displayed_view_id(ws).or(self.shown_view);
        view.is_some_and(|view| self.dialogs.contains_key(&view))
    }
}

/// The displayed chat, when there is one.
fn shown<'a>(ws: &Ws, cx: &'a Cx<'_>) -> Option<&'a Tab> {
    if !ws.is_live_mode() {
        return None;
    }
    displayed_tab(&cx.try_global::<Pcg>()?.0, displayed_view_id(ws))
}

/// Brings the status stack in line with the client. Runs after each projection.
pub(crate) fn after_projection(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(tab) = shown(ws, cx) else {
        return;
    };
    let view = tab.view_id;
    let online = cx.global::<Pcg>().0.phase_for(tab) == Phase::Online;
    let folder = tab.chat.cwd.clone();
    let folder = folder.or_else(|| Some(tab.draft_directory.as_ref()?.path.clone()));
    let folder = folder
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty());
    let look = git::Look {
        view,
        folder,
        busy: tab.chat.busy,
        online,
    };
    let control = &tab.chat.status_stack.control;
    let unread = online && !tab.chat.id.is_empty() && control.snapshot.is_none();
    if ws.status_card.shown_view.replace(view) != Some(view) {
        ws.workspace.composer.status_ui.leave_chat();
    }
    let open: Vec<u64> = ws.status_card.dialogs.keys().copied().collect();
    let (saved, gone) = cx.update_global::<Pcg, _>(|g, _| {
        if online && (unread || !g.0.opening_tab(view)) {
            g.0.hydrate_session_control(view);
        }
        let gone: Vec<u64> = open
            .iter()
            .copied()
            .filter(|view| g.0.index_of(*view).is_none())
            .collect();
        let saved: Vec<_> = open
            .into_iter()
            .filter_map(|view| Some((view, g.0.take_goal_save_result(view)?)))
            .collect();
        (saved, gone)
    });
    for view in gone {
        ws.status_card.dialogs.remove(&view);
    }
    for (view, (draft, result)) in saved {
        dialogs::saved(ws, view, draft, result, cx);
    }
    dialogs::close_if_done(ws, cx);
    ws.workspace.composer.status_ui.can_review = look.folder.is_some();
    git::sync(ws, look, cx);
    keep_time(ws, cx);
}

/// Repaints while a countdown or a goal's age is on screen.
fn keep_time(ws: &mut Ws, cx: &mut Cx<'_>) {
    if ws.status_card.clock.is_some() {
        return;
    }
    let Some(tick) = tick(ws) else {
        return;
    };
    ws.status_card.clock = Some(cx.spawn(async move |ws, cx| {
        cx.background_executor().timer(tick).await;
        let _ = ws.update(cx, |ws, cx| {
            ws.status_card.clock = None;
            cx.notify();
            keep_time(ws, cx);
        });
    }));
}

/// How often the visible stack changes by itself, or `None` when it does not.
fn tick(ws: &Ws) -> Option<Duration> {
    let composer = &ws.workspace.composer;
    if !composer.status_drawer_open || !ws.shell.active_nav.is_native() {
        return None;
    }
    let snapshot = composer.status_stack.control.snapshot.as_ref()?;
    if shows_countdown(Some(snapshot)) {
        return Some(COUNTDOWN_TICK);
    }
    let goal = snapshot.goal.as_ref()?;
    (goal.status != "done" && !composer.busy).then_some(AGE_TICK)
}

/// Runs a status stack action.
pub(crate) fn handle(
    ws: &mut Ws,
    action: StatusAction,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) {
    let ui_changed = ws
        .workspace
        .composer
        .apply_action(ComposerAction::Status(action.clone()));
    if ui_changed {
        cx.notify();
    }
    match action {
        StatusAction::Toggle(_)
        | StatusAction::ToggleTasks
        | StatusAction::OpenMenu(_)
        | StatusAction::CloseMenu
        | StatusAction::DismissControlError => {}
        StatusAction::RestoredDraft { undo } => draft_store::restored::act(ws, undo, cx),
        StatusAction::Copy(text) => copy(ws, text, cx),
        StatusAction::Confirm(confirm) => {
            dialogs::open(ws, dialogs::Kind::Confirm(confirm), window, cx);
        }
        StatusAction::EditGoal => dialogs::open(ws, dialogs::Kind::EditGoal, window, cx),
        StatusAction::AddCriterion => dialogs::open(ws, dialogs::Kind::AddCriterion, window, cx),
        StatusAction::ShowGoalDetails => dialogs::open(ws, dialogs::Kind::Details, window, cx),
        StatusAction::NewWorktree { base } => {
            dialogs::open_worktree(ws, dialogs::Kind::NewWorktree, base, window, cx);
        }
        StatusAction::ConvertBranch => {
            dialogs::open_worktree(ws, dialogs::Kind::ConvertBranch, None, window, cx);
        }
        StatusAction::OpenPreview { id, in_app } => open_preview(ws, &id, in_app, window, cx),
        StatusAction::SwitchBranch(branch) => git::switch_branch(ws, branch, cx),
        StatusAction::OpenWorktree(path) => git::open_chat_in(ws, path, window, cx),
        StatusAction::OpenReview => {
            if let Some(window) = window {
                right_panel::review::open_project(ws, window, cx);
            }
        }
    }
}

fn copy(ws: &mut Ws, text: String, cx: &mut Cx<'_>) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    ws.workspace.composer.status_ui.copied = Some(text);
    ws.status_card.copied = Some(cx.spawn(async move |ws, cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = ws.update(cx, |ws, cx| {
            ws.workspace.composer.status_ui.copied = None;
            cx.notify();
        });
    }));
    cx.notify();
}

fn open_preview(ws: &mut Ws, id: &str, in_app: bool, window: Option<&mut Window>, cx: &mut Cx<'_>) {
    let previews = &ws.workspace.composer.status_stack.previews;
    let Some(preview) = previews.iter().find(|p| p.id == id) else {
        return;
    };
    let target = preview.target.clone();
    if wings_transcript::file_card::file_link(&target) {
        ws.open_att(target, window, cx);
    } else if in_app {
        browser_pane::open_link(ws, &target, window, cx);
    } else {
        browser_pane::open_external(ws, &target, cx);
    }
}

#[cfg(test)]
mod tests;
