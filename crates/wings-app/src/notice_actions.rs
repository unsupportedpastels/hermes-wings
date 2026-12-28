//! Notices with a next step: expired provider sign-ins and plugin updates that need a review.
use crate::globals::ProtocolClientGlobal;
use crate::live_bridge::native_notify::{
    NativeNotifyKind, NativeNotifyRequest, dispatch_for_entity,
};
use crate::workspace::WingsWorkspace;
use crate::workspace::stage_pill::agent_page_route;
use gpui::{BorrowAppContext, Context, Window};
use wings_i18n::generated::strings as s;
use wings_protocol::core::mail::mail_review::review_profile;
use wings_protocol::core::provider_auth::AuthHealth;
use wings_shell::model::{ToastItem, ToastTone};

pub(crate) const COMMAND_PREFIX: &str = "notice:";
const SIGN_IN: &str = "sign-in";
const REFRESH: &str = "refresh";
const PLUGINS: &str = "plugins";
/// Desktop's provider accounts page, where a sign-in starts.
const ACCOUNTS_ROUTE: &str = "/settings?tab=providers&pview=accounts";

fn toast_id(profile: &str, provider: &str) -> String {
    format!("{COMMAND_PREFIX}{profile}:{provider}")
}

fn command(verb: &str, h: &AuthHealth) -> String {
    format!("{COMMAND_PREFIX}{verb}:{}:{}", h.profile, h.provider)
}

fn title(h: &AuthHealth) -> String {
    if h.unreachable() {
        format!("{} verification unavailable", h.label)
    } else {
        format!("{} sign-in expired", h.label)
    }
}

fn message(h: &AuthHealth) -> String {
    let label = &h.label;
    if !h.detail.is_empty() {
        h.detail.clone()
    } else if h.unreachable() {
        format!("Could not reach {label} to verify sign-in. Click Refresh to retry.")
    } else {
        format!("{label} sign-in expired. Sign in again, then click Refresh.")
    }
}

fn stale_toast(h: &AuthHealth) -> ToastItem {
    let tone = if h.unreachable() {
        ToastTone::Neutral
    } else {
        ToastTone::Warning
    };
    let refresh = if h.refreshing {
        s::INBOX_REFRESHING
    } else {
        s::COMMON_REFRESH
    };
    let mut toast = ToastItem::new(toast_id(&h.profile, &h.provider), title(h), tone)
        .with_action(s::NOTIFICATIONS_MCP_SIGN_IN, command(SIGN_IN, h))
        .with_second_action(refresh, command(REFRESH, h))
        .staying();
    toast.message = Some(message(h));
    toast
}

/// Brings the notices in line with what the gateway last pushed.
pub(crate) fn sync_notices(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if !ws.is_live_mode() || !cx.has_global::<ProtocolClientGlobal>() {
        return;
    }
    let notices =
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.take_provider_auth_notices());
    let Some(notices) = notices else {
        return;
    };
    let want: Vec<ToastItem> = notices.stale.iter().map(stale_toast).collect();
    ws.shell
        .toasts
        .retain(|t| !t.id.starts_with(COMMAND_PREFIX) || want.iter().any(|w| w.id == t.id));
    for toast in want {
        ws.shell.push_toast(toast);
    }
    for label in notices.restored {
        ws.push_toast(&format!("{label} reconnected."), None, ToastTone::Success);
    }
    let requests = notices.expired.iter().map(|h| {
        let mut req = NativeNotifyRequest::new(NativeNotifyKind::Credits, title(h), message(h));
        req.global = true;
        req
    });
    let (card, active) = (ws.active_card_token(cx), ws.secondary.active_secret());
    dispatch_for_entity(ws, requests.collect(), &[&card, &active], cx);
    cx.notify();
}

/// Gives a plugin-review notice its way to the Plugins page of the agent that raised it.
pub(crate) fn link_plugin_review(ws: &mut WingsWorkspace, toast_id: &str, notice_id: &str) {
    if let Some(profile) = review_profile(notice_id)
        && let Some(toast) = ws.shell.toasts.iter_mut().find(|t| t.id == toast_id)
    {
        toast.action_label = Some(s::CONNECTORS_PAGE_DIALOG_OPEN_PLUGINS.to_owned());
        toast.action_command = Some(format!("{COMMAND_PREFIX}{PLUGINS}:{profile}:"));
    }
}

fn plugins_route(profile: &str) -> String {
    format!(
        "{}&panel=capabilities&tab=plugins",
        agent_page_route(profile, None)
    )
}

/// Runs a notice button. The notice leaves first, so its close is not read as a dismissal.
pub(crate) fn run(
    ws: &mut WingsWorkspace,
    command: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let mut parts = command.splitn(3, ':');
    let (Some(verb), Some(profile), Some(provider)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };
    if verb == PLUGINS {
        return ws.open_settings_route(&plugins_route(profile), window, cx);
    }
    ws.shell.dismiss_toast(&toast_id(profile, provider));
    if verb == SIGN_IN {
        ws.open_settings_route(ACCOUNTS_ROUTE, window, cx);
    } else if verb == REFRESH && cx.has_global::<ProtocolClientGlobal>() {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.refresh_provider_auth(profile, provider)
        });
        sync_notices(ws, cx);
    }
}

/// Remembers a notice the user closed, so the same failure does not bring it back.
pub(crate) fn dismissed(ws: &WingsWorkspace, id: &str, cx: &mut Context<WingsWorkspace>) {
    if let Some((profile, provider)) = id
        .strip_prefix(COMMAND_PREFIX)
        .and_then(|rest| rest.split_once(':'))
        && ws.shell.toasts.iter().any(|t| t.id == id)
        && cx.has_global::<ProtocolClientGlobal>()
    {
        cx.update_global::<ProtocolClientGlobal, _>(|g, _| {
            g.0.dismiss_provider_auth(profile, provider);
        });
    }
}

#[cfg(test)]
#[path = "notice_actions_tests.rs"]
mod tests;
