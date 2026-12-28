//! Local-gateway startup outside the chooser: autostart on launch, manual reconnect, and
//! finding the gateway again after it restarted on another loopback port.
//!
//! Mirrors `redialLocalGateway` in `apps/desktop/electron/local-gateway.ts`.

use super::{local, local_manager, spawn_bg};
use crate::globals::ProtocolClientGlobal;
use crate::live_client::redact_display_url;
use crate::runtime::sanitize_error_message;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::session_actions::connection_notice_glue::tell_stopped;
use gpui::{BorrowAppContext, Context, Window};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wings_i18n::first_run as copy;
use wings_protocol::api::Connection;
use wings_protocol::core::Phase;
use wings_protocol::local_gateway::{
    EnsureOutcome, LOCAL_TICKET_FAILED, is_registered_local, register_local_gateway,
    registered_local_gateway,
};

type WsCx<'a> = Context<'a, WingsWorkspace>;

/// Shortest pause between two unattended `gateway ensure` runs while the gateway is gone.
const RECOVER_GAP: Duration = Duration::from_secs(15);
const RECOVER_GAP_MAX: Duration = Duration::from_secs(300);

/// Orphans any local start still running: its result must not replace a newer choice.
pub(crate) fn cancel_local_start(ws: &mut WingsWorkspace) {
    ws.first_run.local_seq = ws.first_run.local_seq.wrapping_add(1);
    ws.first_run.local_starting = false;
    ws.first_run.local_waiting = false;
    if std::mem::take(&mut ws.first_run.local_autostart) {
        ws.live.connect_busy = false;
    }
}

pub(super) fn finish_local_ensure(
    ws: &mut WingsWorkspace,
    outcome: EnsureOutcome,
    save_mode: bool,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) {
    let origin = outcome.endpoint.api_origin.clone();
    let previous = registered_local_gateway().map(|ep| ep.api_origin);
    register_local_gateway(Some(outcome.endpoint));
    if save_mode && let Some(paths) = ws.first_run.active_persist_paths() {
        let _ = local::save_local_mode_to(&paths.setup_mode_path);
    }
    ws.first_run.configured = true;
    ws.first_run.open = false;
    if let Some(previous) = previous
        && cx.has_global::<ProtocolClientGlobal>()
        && cx.update_global::<ProtocolClientGlobal, _>(|g, _| g.0.rehome(&previous, &origin))
    {
        // The same gateway came back: keep open chats and drafts, only the address moved.
        ws.gateway_url = Some(redact_display_url(&origin));
        ws.live.connect_error = None;
        ws.sync_live_after(win, cx);
        return;
    }
    ws.connect_connection(
        Connection {
            url: origin,
            token: String::new(),
            oauth: false,
            profile: crate::default_agent::local_profile(),
        },
        win,
        cx,
    );
}

pub(crate) fn start_saved_local_startup(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) {
    ws.first_run.local_seq = ws.first_run.local_seq.wrapping_add(1);
    let seq = ws.first_run.local_seq;
    ws.live.connect_busy = true;
    ws.first_run.local_autostart = true;
    let backend = Arc::clone(&ws.first_run.backend);
    let manager = local_manager(cx);
    spawn_bg(
        "wings-local-autostart",
        win,
        cx,
        move || {
            let (state, home) = backend.detect_local()?;
            let local::LocalInstallState::Installed { backend: cand, .. } = state else {
                return Err(copy::LOCAL_START_UNAVAILABLE.to_owned());
            };
            backend.ensure_local(&manager, &cand, home.as_deref())
        },
        move |ws, out, w, cx| {
            if ws.first_run.local_seq != seq {
                return;
            }
            ws.first_run.local_autostart = false;
            ws.live.connect_busy = false;
            let fail = copy::LOCAL_START_UNAVAILABLE;
            match out.unwrap_or_else(|| Err(fail.to_owned())) {
                Ok(outcome) => finish_local_ensure(ws, outcome, false, w, cx),
                Err(err) => {
                    ws.live.connect_error = Some(sanitize_error_message(&err, &[]));
                    // Said at the first failure of an outage; later tries stay quiet.
                    if ws.first_run.recover_tries == 1 {
                        tell_stopped(ws, cx);
                    }
                    cx.notify();
                }
            }
        },
    );
}

/// A manual retry may look for the local gateway again at once.
pub(crate) fn allow_local_recovery(ws: &mut WingsWorkspace) {
    ws.first_run.recover_after = None;
    ws.first_run.recover_tries = 0;
}

/// Runs `gateway ensure` again when tickets fail because the local gateway's owner is gone
/// (crash, stop, update restart). The next owner usually listens on another port.
pub(crate) fn recover_lost_local(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    let Some(global) = cx.try_global::<ProtocolClientGlobal>() else {
        return;
    };
    let client = &global.0;
    if client.phase == Phase::Online {
        return allow_local_recovery(ws);
    }
    let gone = client.phase == Phase::Lost
        && client.recovery.reason == LOCAL_TICKET_FAILED
        && client.gateway_url().is_some_and(is_registered_local);
    let now = Instant::now();
    if !gone
        || ws.first_run.local_autostart
        || ws.first_run.recover_after.is_some_and(|at| now < at)
    {
        return;
    }
    let gap = RECOVER_GAP * 2u32.pow(ws.first_run.recover_tries.min(5));
    ws.first_run.recover_after = Some(now + gap.min(RECOVER_GAP_MAX));
    ws.first_run.recover_tries = ws.first_run.recover_tries.saturating_add(1);
    start_saved_local_startup(ws, win, cx);
}

/// Forgets the local-mode marker once another gateway is the one in use.
pub(crate) fn sync_setup_mode(ws: &WingsWorkspace, conn: &Connection) {
    if !is_registered_local(&conn.url)
        && let Some(paths) = ws.first_run.active_persist_paths()
    {
        local::clear_local_mode_at(&paths.setup_mode_path);
    }
}

impl WingsWorkspace {
    /// Reconnects to the last saved connection in one click.
    pub fn reconnect_saved(&mut self, win: &mut Window, cx: &mut WsCx<'_>) {
        if self.is_dialing() || self.live.login.busy() {
            return;
        }
        let paths = self.first_run.active_persist_paths();
        if paths.is_some_and(|p| local::load_local_mode_from(&p.setup_mode_path)) {
            self.live.connect_error = None;
            start_saved_local_startup(self, win, cx);
            cx.notify();
        } else if let Some(saved) = self.restore_saved_connection(cx) {
            self.connect_connection(saved, win, cx);
        } else if let Some(last) = self.live.saved_connection.clone() {
            self.set_gateway_text(&last.url, false, cx);
            if last.oauth {
                self.toggle_browser_signin(win, cx);
            } else {
                self.connect_from_card(win, cx);
            }
        }
    }
}
