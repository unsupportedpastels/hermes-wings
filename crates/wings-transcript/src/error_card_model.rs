//! State of a failed turn's card, and what its controls ask the host to do.

use wings_protocol::core::ErrorCardData;
use wings_protocol::core::error_surface::{ErrorAction, ErrorActions, ErrorSurface};

use crate::error_copy::error_card_text;

/// A failed turn's card with its words resolved. The host fills in the clocks and the facts about
/// the chat's gateway.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ErrorCardItem {
    pub surface: Option<ErrorSurface>,
    pub title: String,
    pub body: String,
    /// Raw error text, for the details only.
    pub error: String,
    pub model: String,
    pub provider: String,
    pub failed_at_ms: Option<i64>,
    /// Retry sends the composer's draft, where the refused prompt went.
    pub draft_restored: bool,
    /// Local `HH:mm` of the reset.
    pub reset_clock: String,
    /// Local `h:mm AM` of the reset.
    pub reset_time: String,
    /// A later reply went through: one quiet line instead of a card.
    pub resolved: bool,
    /// The chat's gateway runs on another machine, so its folders cannot be opened here.
    pub remote: bool,
    /// The chat's last word while it is idle: only then may its prompt be sent again.
    pub tail: bool,
    /// Hermes knows where the failing provider bills.
    pub billing_known: bool,
    /// True when the failed turn was started by a delivered background result (no prompt to retry).
    pub answers_delivered: bool,
}

impl ErrorCardItem {
    pub fn new(data: &ErrorCardData, now_ms: i64) -> Self {
        let (title, body) = error_card_text(data.surface.as_ref(), "", now_ms);
        let billing_known = data.surface.as_ref().is_some_and(|s| {
            s.code == "usage_window"
                || s.provider.is_empty()
                || s.provider.eq_ignore_ascii_case("nous")
        });
        Self {
            surface: data.surface.clone(),
            title,
            body,
            error: data.error.clone(),
            model: data.model.clone(),
            provider: data.provider.clone(),
            failed_at_ms: data.failed_at_ms,
            draft_restored: data.draft_restored,
            billing_known,
            ..Self::default()
        }
    }

    /// Fills in the reset's local `h:mm AM` and `HH:mm`, which the words may name.
    pub fn set_reset_clocks(&mut self, time: String, clock: String, now_ms: i64) {
        (self.title, self.body) = error_card_text(self.surface.as_ref(), &clock, now_ms);
        (self.reset_time, self.reset_clock) = (time, clock);
    }

    pub fn is_free_plan_limit(&self) -> bool {
        self.surface
            .as_ref()
            .is_some_and(ErrorSurface::is_free_plan_limit)
    }

    /// The actions this card can carry out, in order.
    pub fn actions(&self, now_ms: i64) -> ErrorActions {
        let can_rerun = !self.answers_delivered;
        let Some(surface) = &self.surface else {
            return ErrorActions {
                primary: can_rerun.then_some(ErrorAction::Retry),
                secondary: None,
            };
        };
        let mut actions = surface.actions_with_rerun(now_ms, can_rerun);
        // Another machine's disk has no folder to open here: once space is free there, Retry is left.
        if self.remote && actions.primary == Some(ErrorAction::OpenHermesFolder) {
            let retry = (can_rerun && !surface.tools_may_have_run).then_some(ErrorAction::Retry);
            actions = ErrorActions {
                primary: actions.secondary.or(retry),
                secondary: None,
            };
        }
        let usable = |a: &ErrorAction| match a {
            ErrorAction::OpenBilling => self.billing_known,
            ErrorAction::RetryAtReset => self.tail,
            _ => true,
        };
        ErrorActions {
            primary: actions.primary.filter(usable),
            secondary: actions.secondary.filter(usable),
        }
    }

    pub fn is_degraded(&self, now_ms: i64) -> bool {
        self.surface.as_ref().is_none_or(|s| s.is_degraded(now_ms))
    }

    /// False for a plan limit, which is not a fault.
    pub fn shows_details(&self) -> bool {
        self.surface
            .as_ref()
            .is_none_or(|s| s.code != "usage_window")
    }
}

/// What a control on an error card asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCommand {
    Run(ErrorAction),
    CancelRetry,
    CopyError,
    CopyDetails,
    OpenLogs,
    SendDiagnostics,
    Dismiss,
    ViewPlans,
    SendWhenResets,
    CancelSend,
    SendPrevious,
}

/// How far a free-plan limit's recovery has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlanPhase {
    /// Not this chat's latest turn, or nothing safe to resend.
    #[default]
    Inactive,
    Blocked,
    Queued,
    Offer,
}

/// Which card is doing what, by message ID. Cleared when another chat is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ErrorCardUi {
    /// The one armed retry and when it fires.
    pub retry: Option<(String, i64)>,
    /// The card whose action is still running.
    pub busy: Option<String>,
    pub plan: Option<(String, PlanPhase)>,
}

impl ErrorCardUi {
    pub fn retry_at(&self, id: &str) -> Option<i64> {
        self.retry.as_ref().filter(|r| r.0 == id).map(|r| r.1)
    }

    pub fn is_busy(&self, id: &str) -> bool {
        self.busy.as_deref() == Some(id)
    }

    pub fn plan_phase(&self, id: &str) -> PlanPhase {
        match &self.plan {
            Some((card, phase)) if card == id => *phase,
            _ => PlanPhase::Inactive,
        }
    }
}
