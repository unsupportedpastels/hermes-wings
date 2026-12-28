//! Says what a Steer reached when the connection dropped before the gateway answered it.
use crate::globals::ProtocolClientGlobal;
use crate::workspace::WingsWorkspace;
use gpui::{BorrowAppContext, Context};
use wings_i18n::generated::strings as s;
use wings_protocol::core::queue::LostSteerOutcome;
use wings_shell::model::{ToastItem, ToastTone};

const fn notice(outcome: LostSteerOutcome) -> (ToastTone, &'static str, &'static str) {
    let warn = ToastTone::Warning;
    match outcome {
        LostSteerOutcome::Consumed => (
            warn,
            s::COMPOSER_STEER_ANSWERED_TITLE,
            s::COMPOSER_STEER_ANSWERED_BODY,
        ),
        LostSteerOutcome::NeedsConfirmation => (
            warn,
            s::COMPOSER_STEER_UNANSWERED_TITLE,
            s::COMPOSER_STEER_UNANSWERED_BODY,
        ),
        LostSteerOutcome::RanSeparately => (
            ToastTone::Neutral,
            s::COMPOSER_STEER_RAN_SEPARATELY_TITLE,
            s::COMPOSER_STEER_RAN_SEPARATELY_BODY,
        ),
        LostSteerOutcome::RanSeparatelyFailed => (
            warn,
            s::COMPOSER_STEER_RAN_SEPARATELY_FAILED_TITLE,
            s::COMPOSER_STEER_RAN_SEPARATELY_FAILED_BODY,
        ),
        LostSteerOutcome::Unknown => (
            warn,
            s::COMPOSER_STEER_UNKNOWN_TITLE,
            s::COMPOSER_STEER_UNKNOWN_BODY,
        ),
    }
}

pub(crate) fn show_lost_steers(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let notices = cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.take_steer_notices());
    for n in notices {
        let (tone, title, body) = notice(n.outcome);
        let mut toast = ToastItem::new(format!("lost-steer:{}", n.admission_id), title, tone);
        toast.message = Some(body.to_owned());
        ws.shell.push_toast(toast);
        cx.notify();
    }
}
