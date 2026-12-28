//! Interface state and actions of the status stack that the gateway does not know about: open
//! sections, menus, the git strip and the countdown clock.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{Pixels, Point};
use wings_protocol::core::status_stack::{
    SessionControlHeartbeat, SessionControlLoop, SessionControlSnapshot, Stamp,
};

use super::{ComposerMenu, ComposerState};

/// One of the three automations a chat can carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Goal,
    Loop,
    Heartbeat,
}

/// Which row a status menu belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusMenuKind {
    Control(ControlKind),
    Git,
}

/// The open status menu; `at` is the pointer position of a right-click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusMenu {
    pub kind: StatusMenuKind,
    pub at: Option<Point<Pixels>>,
}

/// A destructive step that asks first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlConfirm {
    ClearGoal,
    ClearCriteria,
    /// One-based criterion number, as the gateway counts them.
    RemoveCriterion(usize),
    StopLoop,
    ClearHeartbeat,
}

/// Actions of the status stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusAction {
    /// Opens or closes a goal, loop or heartbeat section.
    Toggle(ControlKind),
    /// Opens or folds what "2 tasks running" stands for.
    ToggleTasks,
    /// Takes a restored message out again, or only closes its notice.
    RestoredDraft {
        undo: bool,
    },
    OpenMenu(StatusMenu),
    CloseMenu,
    Confirm(ControlConfirm),
    EditGoal,
    AddCriterion,
    ShowGoalDetails,
    DismissControlError,
    Copy(String),
    /// Opens an output outside the app, or inside it with Cmd/Ctrl held.
    OpenPreview {
        id: String,
        in_app: bool,
    },
    OpenReview,
    /// Asks for a branch name, then starts a chat in a new worktree cut from `base` (`None` = HEAD).
    NewWorktree {
        base: Option<String>,
    },
    ConvertBranch,
    SwitchBranch(String),
    /// Starts a chat in an existing worktree.
    OpenWorktree(String),
}

/// One checkout of the repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: String,
    pub branch: String,
}

/// What the git strip shows about the chat's folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitStrip {
    pub path: String,
    /// `None` when detached.
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub detached: bool,
    pub ahead: u64,
    pub behind: u64,
    pub added: u64,
    pub removed: u64,
    pub untracked: u64,
    /// Other checkouts to jump to, without the current one.
    pub worktrees: Vec<GitWorktree>,
}

/// What is known about the chat's folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GitInfo {
    /// Not read yet: only the labels the session carries are shown.
    #[default]
    Unknown,
    NotRepo,
    Repo(GitStrip),
}

impl GitInfo {
    pub fn repo(&self) -> Option<&GitStrip> {
        match self {
            Self::Repo(strip) => Some(strip),
            Self::Unknown | Self::NotRepo => None,
        }
    }
}

/// Interface state of the status stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusUi {
    pub goal_open: bool,
    pub loop_open: bool,
    pub heartbeat_open: bool,
    pub menu: Option<StatusMenu>,
    /// The control error the user closed; the next different one shows again.
    pub dismissed_error: Option<String>,
    /// Text whose copy button currently shows a check mark.
    pub copied: Option<String>,
    pub git: GitInfo,
    /// Simple mode: running work is one line until it is pressed.
    pub simple: bool,
    /// That line was pressed in this chat.
    pub tasks_open: bool,
    /// `true` while `background_task_count` represents unhydrated roster placeholders
    /// rather than live `process.list` rows (excluded from Simple mode's running line).
    pub background_placeholder: bool,
    /// The agent a message goes to while Wings is switching to it.
    pub send_target: Option<String>,
    /// The text was moved here from a chat that is gone.
    pub restored: bool,
    /// `true` once the app can show the Review panel; the git strip links to it only then.
    pub can_review: bool,
    /// Fixed clock for tests and captures, in seconds; `None` uses the system clock.
    pub fixed_now: Option<Stamp>,
}

impl StatusUi {
    /// Seconds since the epoch.
    pub fn now(&self) -> f64 {
        self.fixed_now.map(Stamp::secs).unwrap_or_else(|| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH);
            now.map_or(0.0, |d| d.as_secs_f64())
        })
    }

    pub fn is_open(&self, kind: ControlKind) -> bool {
        match kind {
            ControlKind::Goal => self.goal_open,
            ControlKind::Loop => self.loop_open,
            ControlKind::Heartbeat => self.heartbeat_open,
        }
    }

    /// `true` when any goal, loop or heartbeat section is open.
    pub fn any_open(&self) -> bool {
        self.goal_open || self.loop_open || self.heartbeat_open
    }

    /// Forgets what belongs to one chat when another one is shown.
    pub fn leave_chat(&mut self) {
        let background_placeholder = self.background_placeholder;
        let can_review = self.can_review;
        let fixed_now = self.fixed_now;
        let simple = self.simple;
        *self = Self {
            background_placeholder,
            can_review,
            fixed_now,
            simple,
            ..Self::default()
        };
    }
}

/// `true` while a loop or heartbeat shows a running countdown.
pub fn shows_countdown(snapshot: Option<&SessionControlSnapshot>) -> bool {
    snapshot.is_some_and(|s| {
        let next_loop = s
            .loop_ctl
            .as_ref()
            .and_then(SessionControlLoop::counting_down_to);
        let next_beat = s
            .heartbeat
            .as_ref()
            .and_then(SessionControlHeartbeat::counting_down_to);
        next_loop.or(next_beat).is_some()
    })
}

/// Applies the part of `action` that only changes the interface.
pub(super) fn apply(state: &mut ComposerState, action: StatusAction) -> bool {
    let closed = state.status_ui.menu.take().is_some();
    let changed = match action {
        StatusAction::Toggle(kind) => {
            let ui = &mut state.status_ui;
            let open = match kind {
                ControlKind::Goal => &mut ui.goal_open,
                ControlKind::Loop => &mut ui.loop_open,
                ControlKind::Heartbeat => &mut ui.heartbeat_open,
            };
            *open = !*open;
            true
        }
        StatusAction::ToggleTasks => {
            let open = !state.status_ui.tasks_open;
            state.status_ui.tasks_open = open;
            // Whoever opens the line wants to see the rows.
            (state.subagents.expanded, state.status_stack_expanded) = (open, open);
            true
        }
        StatusAction::OpenMenu(menu) => {
            if state.open_menu != ComposerMenu::None {
                state.apply_action(super::ComposerAction::DismissMenu);
            }
            state.status_ui.menu = Some(menu);
            true
        }
        StatusAction::DismissControlError => {
            let error = state.status_stack.control.error.clone();
            let changed = state.status_ui.dismissed_error != error;
            state.status_ui.dismissed_error = error;
            changed
        }
        _ => false,
    };
    changed || closed
}
