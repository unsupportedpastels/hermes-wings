//! Dialogs of the status stack: confirmations, "Edit goal", "Add criterion", goal details and the
//! two worktree dialogs.
//!
//! A dialog belongs to one chat. It stays open, with its text, while that chat's connection is
//! down. Nothing is sent without a click, and a goal that changed meanwhile is never overwritten.

use gpui::{AppContext, BorrowAppContext, Entity, FocusHandle, Focusable, Subscription, Window};
use serde_json::{Value, json};
use wings_composer::model::ControlConfirm;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::generated::strings as s;
use wings_i18n::templates;
use wings_protocol::core::Phase;
use wings_protocol::core::status_stack::{
    GoalRound, GoalSaveError, GoalSaveKind, SessionControlGoal, SessionControlSnapshot,
};

use super::git::{self, Branch};
use super::worktree::{self, Place, clean_name, git_ref};
use super::{Cx, Ws, shown};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::status_stack_controls_glue::run_control;
use crate::workspace::draft_store::displayed_view_id;

#[cfg(test)]
#[path = "worktree_shortcut_tests.rs"]
mod shortcut_tests;

/// What a dialog is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Confirm(ControlConfirm),
    EditGoal,
    AddCriterion,
    Details,
    NewWorktree,
    ConvertBranch,
}

/// What the dialog was opened about; an answer applies only while it is still there.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Subject {
    Goal(GoalRound, Option<String>),
    Prompt(String),
    Folder,
}

pub(crate) struct Dialog {
    pub(crate) kind: Kind,
    /// Identity of this dialog: a late reply never touches a newer one.
    pub(crate) draft: u64,
    subject: Subject,
    pub(crate) input: Option<Entity<ComposerInput>>,
    /// The text that was sent; typing after Save is kept.
    sent: Option<String>,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    /// Focused first: Cancel for confirmations.
    pub(crate) focus: FocusHandle,
    _input_events: Option<Subscription>,
    /// The repository of a worktree dialog.
    pub(crate) place: Option<Place>,
}

fn criterion(goal: &SessionControlGoal, number: usize) -> Option<String> {
    goal.subgoals.get(number.checked_sub(1)?).cloned()
}

fn subject(kind: &Kind, snapshot: Option<&SessionControlSnapshot>) -> Option<Subject> {
    let goal = snapshot.and_then(|s| s.goal.as_ref());
    match kind {
        Kind::NewWorktree | Kind::ConvertBranch => Some(Subject::Folder),
        Kind::Confirm(ControlConfirm::StopLoop) => {
            let prompt = snapshot?.loop_ctl.as_ref()?.prompt.clone();
            Some(Subject::Prompt(prompt))
        }
        Kind::Confirm(ControlConfirm::ClearHeartbeat) => {
            let prompt = snapshot?.heartbeat.as_ref()?.prompt.clone();
            Some(Subject::Prompt(prompt))
        }
        Kind::Confirm(ControlConfirm::RemoveCriterion(number)) => {
            let text = criterion(goal?, *number)?;
            Some(Subject::Goal(GoalRound::of(goal?), Some(text)))
        }
        Kind::Confirm(_) | Kind::EditGoal | Kind::AddCriterion | Kind::Details => {
            Some(Subject::Goal(GoalRound::of(goal?), None))
        }
    }
}

/// `true` while the confirmed thing is still the one the dialog named.
fn still_there(dialog: &Dialog, snapshot: Option<&SessionControlSnapshot>) -> bool {
    subject(&dialog.kind, snapshot).is_some_and(|now| now == dialog.subject)
}

impl Kind {
    fn input(&self) -> Option<(&'static str, bool)> {
        match self {
            Self::EditGoal => Some(("", false)),
            Self::AddCriterion => Some((s::STATUS_STACK_CONTROL_ADD_CRITERION_PLACEHOLDER, false)),
            Self::NewWorktree => Some((s::SIDEBAR_PROJECTS_BRANCH_PLACEHOLDER, true)),
            Self::ConvertBranch => Some((s::SIDEBAR_PROJECTS_CONVERT_BRANCH_PLACEHOLDER, true)),
            Self::Confirm(_) | Self::Details => None,
        }
    }
}

/// The text field of a dialog of this kind.
pub(super) fn field(
    kind: &Kind,
    view: u64,
    cx: &mut Cx<'_>,
) -> Option<(Entity<ComposerInput>, Subscription)> {
    let (placeholder, single_line) = kind.input()?;
    let names_branch = *kind == Kind::NewWorktree;
    let input = cx.new(|cx| {
        let mut input = ComposerInput::new(placeholder, single_line, cx);
        if names_branch {
            input = input.with_primary_selection();
        } else if !single_line {
            input.quiet_hint();
        }
        input
    });
    let events = cx.subscribe(&input, move |ws, input, event, cx| match event {
        ComposerInputEvent::Escape => close(ws, view, None, cx),
        // Enter confirms a branch name; in a text it starts a line, as Save is a click.
        ComposerInputEvent::Submit(_) | ComposerInputEvent::Queue(_) if single_line => {
            accept(ws, view, None, cx);
        }
        ComposerInputEvent::Submit(_) | ComposerInputEvent::Queue(_) => {
            input.update(cx, |input, cx| _ = input.insert_undoable("\n", None, cx));
            cx.notify();
        }
        ComposerInputEvent::Changed(_) => {
            if names_branch {
                clean_name(&input, cx);
            } else {
                worktree::point_at(ws, view, 0, cx);
            }
            cx.notify();
        }
        _ => {}
    });
    Some((input, events))
}

pub(super) fn set_field(dialog: &mut Dialog, field: Option<(Entity<ComposerInput>, Subscription)>) {
    (dialog.input, dialog._input_events) = field.unzip();
}

/// Opens a worktree dialog on the strip's repository.
pub(super) fn open_worktree(
    ws: &mut Ws,
    kind: Kind,
    base: Option<String>,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) {
    if let Some(folder) = git::current(ws) {
        open_worktree_at(ws, kind, folder, base, window, cx);
    }
}

/// Keyboard entry uses the same dialog, but can start outside the git strip.
pub(crate) fn new_worktree_shortcut(ws: &mut Ws, window: &mut Window, cx: &mut Cx<'_>) {
    if crate::menu_gate::any_blocking_surface(ws, window, cx)
        || crate::workspace_mutations::group_chat_glue::has_active_room(ws)
    {
        return;
    }
    if let Some(folder) = worktree::shortcut_folder(ws, cx) {
        open_worktree_at(ws, Kind::NewWorktree, folder, None, Some(window), cx);
    }
}

fn open_worktree_at(
    ws: &mut Ws,
    kind: Kind,
    folder: git::Folder,
    base: Option<String>,
    window: Option<&mut Window>,
    cx: &mut Cx<'_>,
) {
    let Some(view) = displayed_view_id(ws) else {
        return;
    };
    let before = ws.status_card.next_draft;
    open(ws, kind, window, cx);
    let opened = ws.status_card.next_draft != before;
    if let Some(dialog) = ws.status_card.dialogs.get_mut(&view).filter(|_| opened) {
        dialog.place = Some(Place::new(folder, base));
        worktree::load(ws, view, cx);
    }
}

/// Opens a dialog on the displayed chat, replacing one that is not saving.
pub(super) fn open(ws: &mut Ws, kind: Kind, window: Option<&mut Window>, cx: &mut Cx<'_>) {
    let Some(tab) = shown(ws, cx) else {
        return;
    };
    let (view, snapshot) = (tab.view_id, tab.chat.status_stack.control.snapshot.clone());
    let Some(subject) = subject(&kind, snapshot.as_ref()) else {
        return;
    };
    if ws.status_card.dialogs.get(&view).is_some_and(|d| d.busy) {
        return;
    }
    ws.status_card.next_draft += 1;
    let draft = ws.status_card.next_draft;
    let (input, events) = field(&kind, view, cx).unzip();
    if let (Kind::EditGoal, Subject::Goal(round, _), Some(input)) = (&kind, &subject, &input) {
        let title = round.title.clone();
        input.update(cx, |input, cx| input.set_text(title, cx));
    }
    let focus = cx.focus_handle();
    if let Some(window) = window {
        crate::menu_gate::remember_dialog_opener(ws, Some(window), cx);
        let first = input.as_ref().map(|input| input.read(cx).focus_handle(cx));
        window.focus(first.as_ref().unwrap_or(&focus), cx);
    }
    let dialog = Dialog {
        kind,
        draft,
        subject,
        input,
        sent: None,
        busy: false,
        error: None,
        focus,
        _input_events: events,
        place: None,
    };
    ws.status_card.dialogs.insert(view, dialog);
    cx.notify();
}

/// Whether the displayed chat has a dialog open.
pub(crate) fn is_open(ws: &Ws) -> bool {
    ws.status_card.is_asking(ws)
}

/// Cancels the dialog, unless its save is under way.
pub(crate) fn close(ws: &mut Ws, view: u64, window: Option<&mut Window>, cx: &mut Cx<'_>) {
    if ws.status_card.dialogs.get(&view).is_none_or(|d| d.busy) {
        return;
    }
    // Backing out of the disk-space question returns to the worktree dialog.
    if let Some(dialog) = ws.status_card.dialogs.get_mut(&view)
        && let Some(place) = &mut dialog.place
        && place.low_disk.take().is_some()
    {
        if let (Some(window), Some(input)) = (window, &dialog.input) {
            window.focus(&input.read(cx).focus_handle(cx), cx);
        }
        return cx.notify();
    }
    let _ = ws.status_card.dialogs.remove(&view);
    crate::menu_gate::restore_dialog_opener(ws, window, cx);
    cx.notify();
}

/// Why Save waits, or `None` when the live chat still holds the goal the dialog was opened on.
pub(crate) fn blocker(ws: &Ws, view: u64, cx: &Cx<'_>) -> Option<&'static str> {
    let dialog = ws.status_card.dialogs.get(&view)?;
    let Subject::Goal(round, _) = &dialog.subject else {
        return None;
    };
    let client = &cx.try_global::<Pcg>()?.0;
    let tab = client.tabs.iter().find(|t| t.view_id == view)?;
    let live = client.phase_for(tab) == Phase::Online && !tab.chat.id.is_empty();
    let snapshot = tab.chat.status_stack.control.snapshot.as_ref();
    match snapshot.and_then(|s| s.goal.as_ref()) {
        _ if !live => Some(s::DESKTOP_CHAT_UPDATES_PAUSED),
        None => Some(s::DESKTOP_CHAT_UPDATES_PAUSED),
        Some(goal) if !round.matches(goal) => Some(s::STATUS_STACK_CONTROL_GOAL_CHANGED_REOPEN),
        Some(_) => None,
    }
}

/// `true` when the main button would do something.
pub(crate) fn can_accept(ws: &Ws, view: u64, cx: &Cx<'_>) -> bool {
    if ws.front_chat() != Some(view) || displayed_view_id(ws) != Some(view) {
        return false;
    }
    let Some(dialog) = ws.status_card.dialogs.get(&view).filter(|d| !d.busy) else {
        return false;
    };
    let text = dialog.input.as_ref().map(|i| i.read(cx).text().trim());
    let filled = text.is_some_and(|t| !t.is_empty());
    let pending = cx.try_global::<Pcg>().is_some_and(|g| {
        let tab = g.0.tabs.iter().find(|t| t.view_id == view);
        tab.is_some_and(|t| t.chat.status_stack.control.pending_action.is_some())
    });
    if dialog.place.as_ref().is_some_and(|p| p.low_disk.is_some()) {
        return true;
    }
    match (&dialog.kind, &dialog.subject) {
        (Kind::EditGoal, Subject::Goal(round, _)) => {
            let changed = text != Some(round.title.trim());
            filled && changed && !pending && blocker(ws, view, cx).is_none()
        }
        (Kind::AddCriterion, _) => filled && !pending && blocker(ws, view, cx).is_none(),
        (Kind::NewWorktree, _) => filled,
        (Kind::ConvertBranch, _) => false,
        _ => true,
    }
}

/// Runs the dialog's main button.
pub(crate) fn accept(ws: &mut Ws, view: u64, window: Option<&mut Window>, cx: &mut Cx<'_>) {
    if !can_accept(ws, view, cx) {
        return;
    }
    let Some(dialog) = ws.status_card.dialogs.get(&view) else {
        return;
    };
    let low = dialog.place.as_ref().and_then(|p| p.low_disk.as_ref());
    if let Some(low) = low {
        let body = low.anyway();
        return git::start_work(ws, body, None, window, cx);
    }
    let text = dialog.input.as_ref().map(|i| i.read(cx).text().to_owned());
    let text = text.unwrap_or_default();
    match dialog.kind.clone() {
        Kind::Details | Kind::ConvertBranch => close(ws, view, window, cx),
        Kind::Confirm(confirm) => {
            let tab = shown(ws, cx).filter(|t| t.view_id == view);
            let snapshot = tab.and_then(|t| t.chat.status_stack.control.snapshot.as_ref());
            let run = still_there(dialog, snapshot);
            close(ws, view, window, cx);
            if run {
                let (wire, args) = request(confirm);
                run_control(ws, wire, args, cx);
            }
        }
        kind @ (Kind::EditGoal | Kind::AddCriterion) => {
            let Subject::Goal(round, _) = dialog.subject.clone() else {
                return;
            };
            let draft = dialog.draft;
            let save = if kind == Kind::EditGoal {
                GoalSaveKind::EditGoal
            } else {
                GoalSaveKind::AddCriterion
            };
            let sent = cx.update_global::<Pcg, _>(|g, _| {
                g.0.save_goal_dialog(view, draft, save, round, &text)
            });
            if let Some(dialog) = ws.status_card.dialogs.get_mut(&view).filter(|_| sent) {
                (dialog.busy, dialog.error, dialog.sent) = (true, None, Some(text));
                cx.notify();
            }
        }
        Kind::NewWorktree => {
            let name = git_ref(&text);
            let mut body = json!({ "branch": name, "name": name });
            let base = dialog.place.as_ref().and_then(|place| place.base.clone());
            if let Some(base) = base.filter(|base| !base.is_empty()) {
                body["base"] = json!(base);
            }
            git::start_work(ws, body, None, window, cx);
        }
    }
}

/// Opens the branch picked in "Convert a branch": where it is checked out, in place for the
/// default branch, or in a new worktree.
pub(crate) fn pick_branch(
    ws: &mut Ws,
    view: u64,
    branch: Branch,
    window: &mut Window,
    cx: &mut Cx<'_>,
) {
    if ws.front_chat() != Some(view)
        || displayed_view_id(ws) != Some(view)
        || ws.status_card.dialogs.get(&view).is_none_or(|d| d.busy)
    {
        return;
    }
    if let Some(path) = branch.path {
        close(ws, view, Some(window), cx);
        return git::open_chat_in(ws, path, Some(window), cx);
    }
    let home = branch.is_default.then(|| branch.name.clone());
    let body = json!({ "existingBranch": branch.name });
    git::start_work(ws, body, home, Some(window), cx);
}

fn request(confirm: ControlConfirm) -> (&'static str, Value) {
    match confirm {
        ControlConfirm::ClearGoal => ("goal.clear", Value::Null),
        ControlConfirm::ClearCriteria => ("subgoal.clear", Value::Null),
        ControlConfirm::RemoveCriterion(index) => ("subgoal.remove", json!({ "index": index })),
        ControlConfirm::StopLoop => ("loop.stop", Value::Null),
        ControlConfirm::ClearHeartbeat => ("heartbeat.clear", Value::Null),
    }
}

/// Finishes the save of dialog `draft`: success closes it, a failure keeps its text.
pub(super) fn saved(
    ws: &mut Ws,
    view: u64,
    draft: u64,
    result: Result<(), GoalSaveError>,
    cx: &mut Cx<'_>,
) {
    let dialog = ws.status_card.dialogs.get_mut(&view);
    let Some(dialog) = dialog.filter(|d| d.draft == draft) else {
        return;
    };
    dialog.busy = false;
    let sent = dialog.sent.take();
    let text = dialog.input.as_ref().map(|i| i.read(cx).text().to_owned());
    match result {
        Ok(()) if sent == text => return close(ws, view, None, cx),
        Ok(()) => {}
        Err(GoalSaveError::Changed) => {
            dialog.error = Some(s::STATUS_STACK_CONTROL_GOAL_CHANGED_REOPEN.to_owned());
        }
        Err(GoalSaveError::Interrupted) => {
            dialog.error = Some(s::DESKTOP_CHAT_UPDATES_PAUSED.to_owned());
        }
        Err(GoalSaveError::Refused(why)) => {
            dialog.error = Some(templates::control_action_failed(&why));
        }
    }
    cx.notify();
}

/// Closes goal dialogs once their goal is done: there is nothing left to edit.
pub(super) fn close_if_done(ws: &mut Ws, cx: &mut Cx<'_>) {
    let Some(tab) = shown(ws, cx) else {
        return;
    };
    let view = tab.view_id;
    let snapshot = tab.chat.status_stack.control.snapshot.as_ref();
    let goal = snapshot.and_then(|s| s.goal.as_ref());
    let done = goal.is_some_and(|goal| goal.status == "done");
    let editing = ws.status_card.dialogs.get(&view);
    let editing = editing.is_some_and(|d| matches!(d.kind, Kind::EditGoal | Kind::AddCriterion));
    if done && editing {
        close(ws, view, None, cx);
    }
}
