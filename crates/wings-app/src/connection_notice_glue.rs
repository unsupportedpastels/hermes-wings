//! Per-tab offline connection notice derivation, retry dispatch, and same-backend
//! redial checks (Hermes Desktop `4bb46d47d198c`, HADESK-1096).

use gpui::{BorrowAppContext, Context, EntityId, Global, Window};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use wings_composer::model::ConnectionNotice;
use wings_i18n::generated::strings;
use wings_protocol::api::Connection;
use wings_protocol::core::wake::{WakeAction, WakeSignal};
use wings_protocol::core::{Client, Phase, Tab};
use wings_protocol::credentials;
use wings_shell::model::{ToastItem, ToastTone};

use crate::connect_card::is_auth_failure_reason;
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::LiveState;
use crate::live_project::{live_project_glue as glue, redact_banner};
use crate::runtime::gateway_bridge_mode;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::norm_profile;

pub(crate) const GW_LOST_TOAST_ID: &str = "gw-connection-lost";
pub(crate) const RECONNECT_NOW_CMD: &str = "gateway:reconnect-now";
pub(crate) const OPEN_GATEWAYS_CMD: &str = "cmd:connections";

#[derive(Default)]
struct EscalationToastState(HashSet<EntityId>);
impl Global for EscalationToastState {}
impl EscalationToastState {
    #[cfg(test)]
    fn active_len(&self) -> usize {
        self.0.len()
    }
}

fn mark_escalation_toast(id: EntityId, cx: &mut Context<WingsWorkspace>) {
    if !cx.has_global::<EscalationToastState>() {
        cx.set_global(EscalationToastState::default());
        cx.on_window_closed(|cx, _| {
            if !cx.has_global::<EscalationToastState>() {
                return;
            }
            let live: HashSet<EntityId> = cx
                .windows()
                .into_iter()
                .filter_map(|w| w.downcast::<WingsWorkspace>()?.entity(cx).ok())
                .map(|e| e.entity_id())
                .collect();
            cx.update_global::<EscalationToastState, _>(|s, _| s.0.retain(|id| live.contains(id)));
        })
        .detach();
    }
    cx.update_global::<EscalationToastState, _>(|s, _| s.0.insert(id));
}

/// Returns `true` when `tab`'s slot is online and it is not waiting on a resume retry.
fn is_tab_online(client: &Client, tab: &Tab) -> bool {
    client.phase_for(tab) == Phase::Online && !tab.retry
}

impl WingsWorkspace {
    /// Returns `true` when connected and this window's displayed tab (falling back to
    /// `selected` or gateway phase before a view is bound) is usable.
    pub(crate) fn is_active_tab_online(&self, cx: &Context<Self>) -> bool {
        if let Some(view_id) = crate::workspace::draft_store::displayed_view_id(self) {
            return self.is_view_online(view_id, cx);
        }
        let online = cx.try_global::<Pcg>().is_some_and(|g| {
            g.0.tabs
                .get(g.0.selected)
                .map_or(g.0.phase == Phase::Online, |t| is_tab_online(&g.0, t))
        });
        self.connection_mode == ConnectionMode::Connected && online
    }

    /// Returns `true` when this window's displayed tab is undergoing a planned backend restart
    /// (Desktop `use-composer-submit.ts:495-543`: non-slash sends hold in the local queue).
    pub(crate) fn is_active_tab_restarting(&self, cx: &Context<Self>) -> bool {
        let displayed = crate::workspace::draft_store::displayed_view_id(self);
        self.is_live_mode()
            && cx.try_global::<Pcg>().is_some_and(|g| {
                crate::live_client::helpers::displayed_tab(&g.0, displayed)
                    .is_some_and(|t| g.0.tab_recovery_restarting(t))
            })
    }

    /// Returns `true` when connected and the tab matching `view_id` is online and not retrying.
    pub(crate) fn is_view_online(&self, view_id: u64, cx: &Context<Self>) -> bool {
        let online = cx.try_global::<Pcg>().is_some_and(|g| {
            g.0.tabs
                .iter()
                .find(|t| t.view_id == view_id)
                .is_some_and(|t| is_tab_online(&g.0, t))
        });
        self.connection_mode == ConnectionMode::Connected && online
    }
}

/// Formats `desktop.machineUnreachable` (`en.ts:5232`), which uses a JS ternary and
/// therefore exists only as a signature entry in `wings-i18n/src/generated.rs`.
pub(crate) fn format_machine_unreachable(machine: &str) -> String {
    let trimmed = machine.trim();
    if trimmed.is_empty() {
        "Machine unreachable".to_owned()
    } else {
        format!("{trimmed} is unreachable")
    }
}

/// Derives `(send_disabled, connection_notice)` for a single chat tab using its own
/// machine state (matching Hermes Desktop `app/chat/connection-status.ts`).
#[cfg(test)]
pub(crate) fn derive_tab_connection_state(
    phase: Phase,
    restarting: bool,
    retry: bool,
    retryable: bool,
    has_painted: bool,
    machine_name: Option<&str>,
) -> (bool, Option<ConnectionNotice>) {
    derive_tab_connection_state_with_reason(
        phase,
        restarting,
        retry,
        retryable,
        has_painted,
        machine_name,
        None,
    )
}

/// Derives `(send_disabled, connection_notice)` for a single chat tab using its own
/// machine state and optional disconnect/recovery `reason`.
///
/// A planned restart stands down both the notice and send hold so messages can queue.
/// While `Lost` or `Setup`, reports [`strings::BOOT_ERRORS_SIGN_IN_AGAIN`] without
/// retry when `reason` is an authentication rejection, and otherwise reports
/// the proxy that is in the way or `machineUnreachable` (with Retry when `Lost` and manual retry is allowed). While `Connecting`,
/// holds Send without showing an unreachable notice. When `Online` with a failed
/// resume (`retry`), holds Send and shows `strings::DESKTOP_SESSION_RECONNECT_FAILED`
/// inline once the transcript is painted.
pub(crate) fn derive_tab_connection_state_with_reason(
    phase: Phase,
    restarting: bool,
    retry: bool,
    retryable: bool,
    has_painted: bool,
    machine_name: Option<&str>,
    reason: Option<&str>,
) -> (bool, Option<ConnectionNotice>) {
    if restarting {
        return (false, None);
    }
    match phase {
        Phase::Lost | Phase::Setup if reason.is_some_and(is_auth_failure_reason) => (
            true,
            Some(ConnectionNotice {
                message: strings::BOOT_ERRORS_SIGN_IN_AGAIN.to_owned(),
                can_retry: false,
                reconnecting: false,
            }),
        ),
        Phase::Lost | Phase::Setup => (
            true,
            Some(ConnectionNotice {
                message: reason
                    .filter(|r| wings_protocol::net_proxy::MESSAGES.contains(r))
                    .map_or_else(
                        || format_machine_unreachable(machine_name.unwrap_or("")),
                        str::to_owned,
                    ),
                can_retry: phase == Phase::Lost && retryable,
                reconnecting: false,
            }),
        ),
        Phase::Connecting => (true, None),
        Phase::Online if retry && has_painted => (
            true,
            Some(ConnectionNotice {
                message: strings::DESKTOP_SESSION_RECONNECT_FAILED.to_owned(),
                can_retry: true,
                reconnecting: false,
            }),
        ),
        Phase::Online if retry => (true, None),
        Phase::Online => (false, None),
    }
}

/// Updates `ws.composer.{send_disabled, connection_notice}` and `ws.transcript.error_banner`
/// for `tab`, suppressing the duplicate transcript banner when an inline notice is active
/// over a painted transcript.
pub(crate) fn sync_composer_connection(
    client: &Client,
    tab: &Tab,
    live: &mut LiveState,
    ws: &mut LoadedWorkspace,
    has_painted: bool,
) {
    ws.transcript.error_banner = if !tab.error.trim().is_empty() {
        Some(redact_banner(&tab.error, client, live)).filter(|s| !s.is_empty())
    } else {
        glue::cached_recovery_banner(client, live)
    };
    let phase = client.phase_for(tab);
    let restarting = client.tab_recovery_restarting(tab);
    let can_manual_retry = client.tab_can_manual_retry(tab);
    let rec_reason = client.recovery_for(tab).reason.trim();
    let tab_err = tab.error.trim();
    let reason = if !rec_reason.is_empty() {
        Some(rec_reason)
    } else if phase == Phase::Setup && !tab_err.is_empty() {
        Some(tab_err)
    } else {
        None
    };
    let host = client
        .gateway_url_for(tab)
        .map(|u| live.host_labels.resolve_for_url(u, &tab.profile))
        .filter(|h| !h.is_empty());
    let (send_disabled, mut notice) = derive_tab_connection_state_with_reason(
        phase,
        restarting,
        tab.retry,
        can_manual_retry,
        has_painted,
        host.as_deref(),
        reason,
    );
    if phase == Phase::Online
        && !restarting
        && has_painted
        && notice.is_none()
        && tab.history.tail_failed()
        && !tab.chat.stored.is_empty()
    {
        notice = Some(ConnectionNotice {
            message: strings::DESKTOP_SESSION_RECONNECT_FAILED.to_owned(),
            can_retry: true,
            reconnecting: false,
        });
    }
    if phase == Phase::Online
        && tab.chat.stored.is_empty()
        && let Some(n) = notice.as_mut()
    {
        n.can_retry = false;
    }
    let target = waiting_target(client, tab, has_painted);
    let reconnect = &live.project_cache.reconnect;
    let paused =
        notice.is_none() && reconnect.paused && target.is_some() && reconnect.waiting == target;
    if paused {
        // Pending on a reachable machine is progress, not an error
        // (Desktop `app/chat/connection-status.ts:193-198,212`).
        notice = Some(ConnectionNotice {
            message: strings::DESKTOP_CHAT_RECONNECTING.to_owned(),
            can_retry: false,
            reconnecting: true,
        });
    }
    // Desktop `connection-status.ts:182,189`: hold Send immediately while a painted
    // chat is re-attaching (`target.is_some()`), while keeping the notice quiet for 2 s.
    ws.composer.send_disabled = send_disabled || target.is_some() || paused;
    ws.composer.connection_notice = notice;
    if ws.composer.connection_notice.is_some() && has_painted {
        ws.transcript.error_banner = None;
    }
}

/// How long a painted chat may wait for its gateway before the composer says so.
pub(crate) const PAUSED_NOTICE_DELAY: Duration = Duration::from_secs(2);

/// The chat `tab` shows while it cannot send yet, without anything having failed.
fn waiting_target(client: &Client, tab: &Tab, has_painted: bool) -> Option<(u64, String)> {
    let pending = match client.phase_for(tab) {
        Phase::Connecting => true,
        Phase::Online => !tab.retry && client.opening_tab(tab.view_id),
        Phase::Lost | Phase::Setup => false,
    };
    let stored = &tab.chat.stored;
    (pending && has_painted && !stored.is_empty() && !client.tab_recovery_restarting(tab))
        .then(|| (tab.view_id, stored.clone()))
}

/// Starts the quiet wait when the shown chat begins to wait, and ends it when the chat is ready.
fn watch_paused_chat(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let c = &cx.global::<Pcg>().0;
    let displayed = crate::workspace::draft_store::displayed_view_id(ws);
    let target = crate::live_client::helpers::displayed_tab(c, displayed).and_then(|tab| {
        let painted = crate::live_project::session_switch::tab_has_renderable(tab);
        waiting_target(c, tab, painted)
    });
    let state = &mut ws.live.project_cache.reconnect;
    if state.waiting == target {
        return;
    }
    (state.waiting, state.paused) = (target.clone(), false);
    if target.is_none() {
        return;
    }
    cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(PAUSED_NOTICE_DELAY).await;
        let _ = weak.update_in(cx, |ws, window, cx| {
            let state = &mut ws.live.project_cache.reconnect;
            if state.waiting == target && !state.paused {
                state.paused = true;
                crate::live_client::live_pump::sync_for_window(ws, window, cx, false);
            }
        });
    })
    .detach();
}

/// Arms or clears the workspace's scheduled reconnect timer for `retry`.
pub(crate) fn arm_retry_timer(
    ws: &mut WingsWorkspace,
    retry: Option<(u64, Duration)>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let Some((id, delay)) = retry else {
        ws.live.last_retry_id = None;
        return;
    };
    if ws.live.last_retry_id == Some(id) {
        return;
    }
    ws.live.last_retry_id = Some(id);
    ws.schedule_client_tick(delay, window, cx, move |c| c.retry_due(id));
}

fn clear_escalation_toast(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    ws.shell.dismiss_toast(GW_LOST_TOAST_ID);
    let id = cx.entity_id();
    if cx.has_global::<EscalationToastState>() {
        cx.update_global::<EscalationToastState, _>(|s, _| {
            s.0.remove(&id);
        });
    }
}

/// Shows the persistent warning toast once per escalated retryable outage and
/// dismisses it once the gateway is back online, returns to setup, or flips to
/// a non-retryable lost state.
pub(crate) fn sync_escalation_toast(
    ws: &mut WingsWorkspace,
    phase: Phase,
    escalated: bool,
    retryable: bool,
    cx: &mut Context<WingsWorkspace>,
) {
    if matches!(phase, Phase::Online | Phase::Setup) || (phase == Phase::Lost && !retryable) {
        clear_escalation_toast(ws, cx);
        return;
    }
    if phase != Phase::Lost || !escalated {
        return;
    }
    let id = cx.entity_id();
    let already = cx
        .try_global::<EscalationToastState>()
        .is_some_and(|s| s.0.contains(&id));
    if already {
        return;
    }
    mark_escalation_toast(id, cx);
    let mut toast = ToastItem::new(
        GW_LOST_TOAST_ID,
        strings::BOOT_ERRORS_GATEWAY_CONNECTION_LOST,
        ToastTone::Warning,
    )
    .with_action(strings::BOOT_ERRORS_RECONNECT_NOW, RECONNECT_NOW_CMD)
    .with_second_action(
        strings::NOTIFICATIONS_ACTIONS_OPEN_GATEWAYS,
        OPEN_GATEWAYS_CMD,
    );
    toast.message = Some(strings::BOOT_ERRORS_GATEWAY_CONNECTION_LOST_DETAIL.to_owned());
    ws.shell.push_toast(toast);
}

/// The Hermes on this computer is gone and did not start again (`use-gateway-boot.ts:1652`). It
/// takes the place of the milder "lost its connection", so an outage is one message.
pub(crate) fn tell_stopped(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let id = cx.entity_id();
    mark_escalation_toast(id, cx);
    let title = strings::BOOT_ERRORS_BACKEND_STOPPED;
    let mut toast = ToastItem::new(GW_LOST_TOAST_ID, title, ToastTone::Danger)
        .staying()
        .with_action(strings::BOOT_ERRORS_RESTART_HERMES, RECONNECT_NOW_CMD);
    toast.message = Some(strings::BOOT_ERRORS_BACKGROUND_EXITED.to_owned());
    ws.shell.dismiss_toast(GW_LOST_TOAST_ID);
    ws.shell.push_toast(toast);
    cx.notify();
}

/// Arms the next retry timer and reconciles the escalation toast from `ProtocolClientGlobal`.
pub(crate) fn sync_recovery_hooks(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let (phase, retry, escalated, retryable) = {
        let c = &cx.global::<Pcg>().0;
        (
            c.phase,
            c.retry_timer(),
            c.recovery.escalated,
            c.recovery.retryable,
        )
    };
    arm_retry_timer(ws, retry, window, cx);
    sync_escalation_toast(ws, phase, escalated, retryable, cx);
    crate::first_run::recover_lost_local(ws, window, cx);
    watch_paused_chat(ws, window, cx);
}

/// Forwards a window focus or visibility wake signal to `Client::handle_wake`
/// and syncs workspace state immediately when it initiates a reconnect.
pub(crate) fn handle_window_wake(
    ws: &mut WingsWorkspace,
    signal: WakeSignal,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> WakeAction {
    if !ws.is_live_mode() || ws.options.state_preset.is_some() || !cx.has_global::<Pcg>() {
        return WakeAction::Ignored;
    }
    let now = Instant::now();
    let action = cx.update_global::<Pcg, _>(|g, _| g.0.handle_wake(signal, now));
    if action == WakeAction::Reconnected {
        ws.live.last_retry_id = None;
        ws.sync_from_client(window, cx);
    }
    action
}

/// Retries the selected tab's connection or failed resume without disrupting healthy slots.
pub(crate) fn retry_active_connection(
    ws: &mut WingsWorkspace,
    window: Option<&mut Window>,
    cx: &mut Context<WingsWorkspace>,
) {
    if !ws.is_live_mode() || !cx.has_global::<Pcg>() {
        return;
    }
    ws.flush_live_draft(cx);
    crate::first_run::allow_local_recovery(ws);
    let target_view = crate::workspace::draft_store::displayed_view_id(ws);
    let (retried, is_setup) = cx.update_global::<Pcg, _>(|g, _| {
        let tab_retried = target_view
            .or_else(|| g.0.tabs.get(g.0.selected).map(|t| t.view_id))
            .is_some_and(|view| g.0.retry_tab_connection(view));
        if tab_retried {
            return (true, false);
        }
        if g.0.phase == Phase::Lost && g.0.can_force_reconnect() {
            g.0.recovery.reset_for_retry();
            g.0.force_reconnect();
            return (g.0.phase == Phase::Connecting, false);
        }
        (false, g.0.phase == Phase::Setup)
    });
    if !retried {
        if is_setup && let Some(win) = window {
            clear_escalation_toast(ws, cx);
            ws.reconnect_saved(win, cx);
        }
        return;
    }
    ws.live.last_retry_id = None;
    clear_escalation_toast(ws, cx);
    if let Some(win) = window {
        ws.sync_live_after(win, cx);
    } else {
        ws.project_client_now(cx);
        cx.notify();
    }
}

/// Returns `true` when `conn` redials `client`'s current `Phase::Lost` backend on the
/// same normalized URL, effective profile (empty normalized to `"default"`), and mode.
pub(crate) fn is_same_backend_redial(client: &Client, conn: &Connection) -> bool {
    client.phase == Phase::Lost && is_same_backend(client, conn)
}

fn is_same_backend(client: &Client, conn: &Connection) -> bool {
    let u = conn.url.split('#').next().unwrap_or("").trim();
    let b = u.split('?').next().unwrap_or("");
    let nu = credentials::normalize_base_url(b);
    if nu.is_empty() || b.contains('@') {
        return false;
    }
    if norm_profile(&conn.profile) != client.profile() {
        return false;
    }
    let mode = gateway_bridge_mode(Some(b));
    client.gateway_url().is_some_and(|g| {
        credentials::normalize_base_url(g) == nu && gateway_bridge_mode(Some(g)) == mode
    })
}

/// Applying the connection in use again, with a new sign-in for example, keeps the open chat: it
/// goes the way of a lost connection, which opens its chats again.
pub(crate) fn hang_up_for_same_backend(
    ws: &mut WingsWorkspace,
    conn: &Connection,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let client = cx.try_global::<Pcg>().map(|g| &g.0);
    let online = client.is_some_and(|c| c.phase == Phase::Online && is_same_backend(c, conn));
    if online && ws.is_live_mode() {
        ws.flush_live_draft(cx);
        cx.update_global::<Pcg, _>(|g, _| g.0.lost(String::new()));
        ws.sync_from_client(window, cx);
    }
}

/// Resets offline workspace state before `connect_connection`, preserving painted
/// transcript caches and the live draft when redialing the same lost backend.
pub(crate) fn prepare_connect_redial(
    ws: &mut WingsWorkspace,
    conn: &Connection,
    cx: &mut Context<WingsWorkspace>,
) {
    // Whatever is in the box goes into the client, which keeps it for a return to this machine.
    ws.flush_live_draft_now(cx);
    let same = ws.is_live_mode()
        && cx
            .try_global::<Pcg>()
            .is_some_and(|g| is_same_backend_redial(&g.0, conn));
    if same {
        ws.live.local_setup.cancel();
        ws.live.login.cancel();
        ws.live.connect_error = None;
        ws.live.last_retry_id = None;
    } else {
        ws.live.reset_for_offline();
        glue::reset_offline_workspace(&mut ws.workspace, true);
        ws.workspace.composer.send_disabled = false;
        ws.workspace.composer.connection_notice = None;
        ws.set_live_draft_snapshot(None, String::new(), cx);
    }
    ws.live
        .host_labels
        .sync_from_upstream(ws.secondary.upstream());
}

#[cfg(test)]
#[path = "connection_notice_reconnecting_tests.rs"]
pub(super) mod reconnecting_tests;
#[cfg(test)]
#[path = "connection_notice_release_tests.rs"]
mod release_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::GatewayPortalUpstream;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::api::Event;

    #[test]
    fn auth_rejection_returns_sign_in_notice_instead_of_unreachable() {
        for phase in [Phase::Lost, Phase::Setup] {
            for reason in [
                "Your sign-in expired or was declined. Sign in again.",
                "Gateway closed the connection (code 4401)",
                "Gateway closed the connection (code 4403)",
                "4401",
                "4403",
                "Sign in again to connect",
                "Gateway denied access; check the token or obtain a fresh ticket",
            ] {
                let (disabled, notice) = derive_tab_connection_state_with_reason(
                    phase,
                    false,
                    false,
                    false,
                    true,
                    Some("Homelab"),
                    Some(reason),
                );
                assert!(disabled, "phase={phase:?} reason={reason}");
                let notice = notice.expect("auth notice");
                assert_eq!(notice.message, strings::BOOT_ERRORS_SIGN_IN_AGAIN);
                assert!(!notice.message.to_ascii_lowercase().contains("unreachable"));
                assert!(!notice.can_retry);
            }
        }
        // Auth failure does not offer retry even when `retryable` is passed as true.
        let (_, notice) = derive_tab_connection_state_with_reason(
            Phase::Lost,
            false,
            false,
            true,
            true,
            Some("Homelab"),
            Some("Gateway closed the connection (code 4401)"),
        );
        assert!(!notice.unwrap().can_retry);
    }

    #[test]
    fn a_proxy_that_is_in_the_way_is_named_instead_of_the_machine() {
        for reason in wings_protocol::net_proxy::MESSAGES {
            let (disabled, notice) = derive_tab_connection_state_with_reason(
                Phase::Lost,
                false,
                false,
                true,
                true,
                Some("Homelab"),
                Some(reason),
            );
            let notice = notice.expect("a notice");
            assert!(disabled && notice.can_retry);
            assert_eq!(notice.message, reason);
        }
    }

    #[test]
    fn genuine_network_failures_keep_unreachable_notice_and_sync_reads_recovery_reason() {
        for reason in [
            "ECONNREFUSED",
            "Cannot reach the gateway; check the address and port",
            "Gateway connection timed out",
            "Gateway address lookup or connection failed",
            "Gateway network connection interrupted",
            "Cannot reach gateway for sign-in",
        ] {
            let (disabled, notice) = derive_tab_connection_state_with_reason(
                Phase::Lost,
                false,
                false,
                true,
                true,
                Some("Homelab"),
                Some(reason),
            );
            assert!(disabled);
            assert_eq!(
                notice,
                Some(ConnectionNotice {
                    message: "Homelab is unreachable".into(),
                    can_retry: true,
                    reconnecting: false,
                }),
                "reason={reason}"
            );
        }

        let (tx, _rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "https://homelab.example.test".into(),
            token: "tok-syn".into(),
            profile: "default".into(),
            oauth: true,
        });
        client.event(Event::Connecting(String::new()));
        client.event(Event::Disconnected(
            "Your sign-in expired or was declined. Sign in again.".into(),
        ));
        assert_eq!(client.phase, Phase::Lost);
        let up = GatewayPortalUpstream::offline();
        let mut live = LiveState::new(up.shared_client());
        let mut ws = LoadedWorkspace::empty(None);
        sync_composer_connection(&client, &client.tabs[0], &mut live, &mut ws, false);
        assert!(ws.composer.send_disabled);
        assert_eq!(
            ws.composer.connection_notice,
            Some(ConnectionNotice {
                message: strings::BOOT_ERRORS_SIGN_IN_AGAIN.to_owned(),
                can_retry: false,
                reconnecting: false,
            })
        );
    }

    #[gpui::test]
    fn escalation_toast_carries_open_machines_second_action(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        cx.update(|cx| {
            crate::globals::register_globals(cx, crate::RuntimeOptions::default(), None);
        });
        let win = cx.open_window(gpui::size(gpui::px(1200.0), gpui::px(800.0)), |_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                crate::RuntimeOptions::default(),
                cx,
            )
        });
        let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
        win.update(&mut vcx, |ws, w, cx| {
            sync_escalation_toast(ws, Phase::Lost, true, true, cx);
            let toast = ws
                .shell
                .toasts
                .iter()
                .find(|t| t.id == GW_LOST_TOAST_ID)
                .expect("escalation toast");
            assert_eq!(
                toast
                    .second_action
                    .as_ref()
                    .map(|(l, c)| (l.as_str(), c.as_str())),
                Some((
                    strings::NOTIFICATIONS_ACTIONS_OPEN_GATEWAYS,
                    "cmd:connections"
                ))
            );
            ws.handle_shell_action(
                wings_shell::model::ShellAction::RunCommand("cmd:connections".into()),
                w,
                cx,
            );
            assert_eq!(
                ws.shell.active_nav,
                wings_shell::model::NavDestination::Settings
            );
            assert_eq!(
                ws.secondary.status(cx).route.as_deref(),
                Some(crate::secondary::GATEWAY_SETTINGS_ROUTE)
            );
        })
        .unwrap();
    }

    #[gpui::test]
    fn escalation_toast_open_machines_opens_settings_only_in_clicked_window(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::install_test_guards();
        cx.update(|cx| {
            crate::globals::register_globals(cx, crate::RuntimeOptions::default(), None);
        });
        let w1 = cx.open_window(gpui::size(gpui::px(1200.0), gpui::px(800.0)), |_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                crate::RuntimeOptions::default(),
                cx,
            )
        });
        let w2 = cx.open_window(gpui::size(gpui::px(1200.0), gpui::px(800.0)), |_, cx| {
            WingsWorkspace::from_loaded(
                LoadedWorkspace::empty(None),
                ConnectionMode::Fixture,
                crate::RuntimeOptions::default(),
                cx,
            )
        });
        let (mut v1, mut v2) = (
            gpui::VisualTestContext::from_window(w1.into(), cx),
            gpui::VisualTestContext::from_window(w2.into(), cx),
        );
        w1.update(&mut v1, |ws, _, cx| {
            sync_escalation_toast(ws, Phase::Lost, true, true, cx);
            assert!(ws.shell.toasts.iter().any(|t| t.id == GW_LOST_TOAST_ID));
        })
        .unwrap();
        w2.update(&mut v2, |ws, w, cx| {
            sync_escalation_toast(ws, Phase::Lost, true, true, cx);
            assert!(ws.shell.toasts.iter().any(|t| t.id == GW_LOST_TOAST_ID));
            ws.handle_shell_action(
                wings_shell::model::ShellAction::RunCommand("cmd:connections".into()),
                w,
                cx,
            );
            assert_eq!(
                ws.shell.active_nav,
                wings_shell::model::NavDestination::Settings
            );
            assert_eq!(
                ws.secondary.status(cx).route.as_deref(),
                Some(crate::secondary::GATEWAY_SETTINGS_ROUTE)
            );
        })
        .unwrap();
        w1.read_with(&v1, |ws, cx| {
            assert_eq!(
                ws.shell.active_nav,
                wings_shell::model::NavDestination::Chats
            );
            assert_eq!(ws.secondary.status(cx).route.as_deref(), None);
        })
        .unwrap();
    }
}
