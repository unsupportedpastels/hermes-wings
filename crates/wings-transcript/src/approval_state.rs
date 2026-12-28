//! What an approval card shows and the parts of it that are open.
use crate::scrollbar::ScrollbarState;
use gpui::{AnyView, App, Bounds, FocusHandle, Pixels, ScrollHandle, Window};
use std::cell::Cell;
use std::rc::Rc;
use wings_protocol::core::schedule_pick::ApprovalJob;
use wings_protocol::core::{ApprovalFacts, ApprovalKind};
use wings_ui::scale::px;

/// Longest reason a denial carries (`DENY_REASON_MAX`, `approval.tsx`).
pub const DENY_REASON_MAX: usize = 500;

/// An answer to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalChoice {
    Once,
    Session,
    Always,
    Deny,
}

impl ApprovalChoice {
    /// The `choice` value the gateway expects.
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
            Self::Always => "always",
            Self::Deny => "deny",
        }
    }
}

/// Inline tool-approval prompt attached to an assistant message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalCardModel {
    /// Names the exact request drawn; see `ApprovalCard::key`.
    pub id: String,
    pub facts: ApprovalFacts,
    /// Numbers of the unticked jobs on a card that lists several.
    pub left_out: Vec<u64>,
    /// An answer was sent and the gateway has not confirmed it yet.
    pub waiting: bool,
    /// One-based place of this request among the `total` that queued up with it.
    pub position: usize,
    pub total: usize,
    /// Tool activity is hidden, so the line above a command card is too.
    pub hide_activity: bool,
}

impl Default for ApprovalCardModel {
    fn default() -> Self {
        Self {
            id: String::new(),
            facts: ApprovalFacts {
                allow_once: true,
                ..ApprovalFacts::default()
            },
            left_out: Vec::new(),
            waiting: false,
            position: 1,
            total: 1,
            hide_activity: false,
        }
    }
}

/// `<tool> (plugin approval rule)`: a label the gate made up, which names no real command.
fn is_synthetic(command: &str) -> bool {
    command
        .strip_prefix('<')
        .and_then(|rest| rest.split_once("> ("))
        .is_some_and(|(name, _)| !name.is_empty() && !name.contains('>'))
}

impl ApprovalCardModel {
    /// A command card that offers every answer.
    #[cfg(test)]
    pub(crate) fn command_card(id: &str, command: &str, description: &str) -> Self {
        Self {
            id: id.to_owned(),
            facts: ApprovalFacts {
                command: command.to_owned(),
                description: description.to_owned(),
                allow_once: true,
                allow_session: true,
                allow_always: true,
                ..ApprovalFacts::default()
            },
            ..Self::default()
        }
    }

    pub fn is_command(&self) -> bool {
        self.facts.kind == ApprovalKind::Command
    }

    /// Whether the turn itself waits for the answer: a command or a scheduled job, not a sandbox's
    /// folder or site.
    pub fn asks_in_turn(&self) -> bool {
        self.is_command() || self.facts.kind.is_schedule()
    }

    /// Whether the card shows the description because there is no real command to show.
    pub fn shows_description(&self) -> bool {
        let command = self.facts.command.trim();
        self.facts.kind.is_schedule() || command.is_empty() || is_synthetic(command)
    }

    /// The command as it will run, or the description when there is no real command.
    pub fn details(&self) -> &str {
        if self.shows_description() {
            self.facts.description.trim()
        } else {
            self.facts.command.trim()
        }
    }

    /// The folder or site a sandbox asks for. A site's display name never stands in for its host.
    pub fn target(&self) -> (&str, Option<&str>) {
        match self.facts.kind {
            ApprovalKind::Command | ApprovalKind::Schedule | ApprovalKind::ScheduleEdit => {
                (self.details(), None)
            }
            ApprovalKind::Folder => (self.facts.path.as_str(), None),
            ApprovalKind::Website => match self.facts.label.as_deref() {
                Some(label) if label != self.facts.host => (label, Some(self.facts.host.as_str())),
                _ => (self.facts.host.as_str(), None),
            },
        }
    }

    /// Whether the card may send `choice`.
    pub fn offers(&self, choice: ApprovalChoice) -> bool {
        match choice {
            ApprovalChoice::Once => self.facts.allow_once,
            ApprovalChoice::Session => self.asks_in_turn() && self.facts.allow_session,
            ApprovalChoice::Always => self.facts.allow_always,
            ApprovalChoice::Deny => true,
        }
    }

    /// How many of the listed jobs an allow would keep.
    pub fn kept_jobs(&self) -> usize {
        let kept = |job: &&ApprovalJob| !self.left_out.contains(&job.index);
        self.facts.jobs.iter().filter(kept).count()
    }

    /// Whether an allow has something to allow: a card that lists jobs needs one ticked.
    pub fn can_allow(&self) -> bool {
        self.facts.jobs.is_empty() || self.kept_jobs() > 0
    }

    /// Rows of the command card's options menu; empty when there is nothing to put in it.
    pub fn menu_choices(&self) -> Vec<ApprovalChoice> {
        use ApprovalChoice::{Always, Deny, Session};
        let mut rows: Vec<_> = [Session, Always]
            .into_iter()
            .filter(|&choice| self.offers(choice))
            .collect();
        if self.is_command() && !rows.is_empty() {
            rows.push(Deny);
        }
        rows
    }
}

/// Parts of an approval card that open and close without answering it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalUiAction {
    /// Ticks or unticks a job on a card that lists several.
    ToggleJob(String, u64),
    /// Opens or closes the options menu.
    ToggleMenu(String),
    CloseMenu,
    /// Asks before a permanent allow.
    AskAlways(String),
    CancelAlways,
    /// Allows for good; only the confirmation sends this.
    ConfirmAlways(String),
    /// Opens the reason field of a folder or site card.
    BeginDeny(String),
    CancelDeny,
    /// Denies with what is in the reason field.
    SubmitDeny(String),
    OpenSafetySettings,
}

/// The open options menu and the row picked with the keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalMenu {
    pub card: String,
    pub selected: Option<usize>,
}

/// The open "Always allow…" question. It holds the request it asks about, so what is confirmed is
/// what was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysConfirm {
    pub card: ApprovalCardModel,
    pub focus: AlwaysFocus,
}

/// Focus of the dialog's buttons, in Tab order. It starts on Cancel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysFocus {
    pub cancel: FocusHandle,
    pub allow: FocusHandle,
    pub close: FocusHandle,
}

impl AlwaysFocus {
    pub fn new(cx: &App) -> Self {
        Self {
            cancel: cx.focus_handle(),
            allow: cx.focus_handle(),
            close: cx.focus_handle(),
        }
    }

    /// Whether one of the dialog's buttons has the keyboard.
    pub fn holds(&self, window: &Window) -> bool {
        [&self.cancel, &self.allow, &self.close]
            .iter()
            .any(|handle| handle.is_focused(window))
    }

    /// The button Tab (or Shift+Tab when `back`) moves to.
    pub fn step(&self, back: bool, window: &Window) -> &FocusHandle {
        let ring = [&self.cancel, &self.allow, &self.close];
        let Some(at) = ring.iter().position(|handle| handle.is_focused(window)) else {
            return &self.cancel;
        };
        ring[(at + if back { 2 } else { 1 }) % 3]
    }
}

/// Approval card state that outlives one frame.
#[derive(Clone, Debug, Default)]
pub struct ApprovalUi {
    pub menu: Option<ApprovalMenu>,
    pub confirm: Option<AlwaysConfirm>,
    /// Card whose reason field is open.
    pub denying: Option<String>,
    /// Text field the host mounts for the reason.
    pub deny_input: Option<AnyView>,
    /// The answer that was sent and the card it was sent for.
    pub sent: Option<(String, ApprovalChoice)>,
    /// Cards queued since the queue was last empty.
    seen: Vec<String>,
    pub(crate) scroll: ScrollHandle,
    pub(crate) scrollbar: ScrollbarState,
    pub(crate) dialog_scroll: ScrollHandle,
    pub(crate) dialog_scrollbar: ScrollbarState,
    pub(crate) trigger: Rc<Cell<Bounds<Pixels>>>,
}

impl PartialEq for ApprovalUi {
    fn eq(&self, other: &Self) -> bool {
        (&self.menu, &self.confirm, &self.denying, &self.sent)
            == (&other.menu, &other.confirm, &other.denying, &other.sent)
            && self.seen == other.seen
    }
}

impl ApprovalUi {
    /// Whether the command box has more than it shows and draws a scrollbar to say so.
    pub fn command_scroll_marked(&self) -> bool {
        self.scroll.max_offset().y > px(0.5) && self.scrollbar.thumb_opacity() > 0.0
    }

    /// Tracks the queued cards, oldest first, and returns the front one's place and the total
    /// (`$approvalStackSizes`, `store/prompts.ts`). Whatever was open on a card that is no longer
    /// in front closes with it.
    pub fn sync_queue(&mut self, queued: &[String]) -> (usize, usize) {
        if !queued.iter().any(|id| self.seen.contains(id)) {
            self.seen.clear();
        }
        for id in queued {
            if !self.seen.contains(id) {
                self.seen.push(id.clone());
            }
        }
        let front = queued.first().map(String::as_str);
        let before = self.sent.as_ref().map(|(id, _)| id.clone());
        self.keep_only(front);
        if before.as_deref() != front && before.is_some() {
            self.scroll = ScrollHandle::new();
        }
        let total = self.seen.len();
        (total.saturating_sub(queued.len()) + 1, total)
    }

    /// Closes everything that belongs to a card other than `front`.
    pub fn keep_only(&mut self, front: Option<&str>) {
        self.menu.take_if(|m| Some(m.card.as_str()) != front);
        self.confirm.take_if(|c| Some(c.card.id.as_str()) != front);
        self.denying.take_if(|id| Some(id.as_str()) != front);
        self.sent.take_if(|(id, _)| Some(id.as_str()) != front);
    }

    /// Whether `id`'s reason field is open.
    pub fn is_denying(&self, id: &str) -> bool {
        self.denying.as_deref() == Some(id)
    }

    /// The answer in flight for `id`.
    pub fn sent_for(&self, id: &str) -> Option<ApprovalChoice> {
        self.sent
            .as_ref()
            .filter(|(card, _)| card == id)
            .map(|&(_, choice)| choice)
    }
}
