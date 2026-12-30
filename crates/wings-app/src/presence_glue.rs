//! Owner-scoped `client.activity`. Focus gates claims but is never evidence of input.
//! No connection ID, profile, event details, or absolute input time leave this window.

use std::time::{Duration, Instant};

use gpui::{BorrowAppContext, Context, Div, InteractiveElement, Window};
use serde_json::Value;
use wings_protocol::api::ADMITTED_NOTHING;
use wings_protocol::core::{
    CLIENT_ACTIVITY_MAX_SESSION_ID_LEN, Client, ClientActivityBasis, ClientActivityParams,
    PresenceCapabilities, PresenceSendDecision, PresenceTracker,
};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};

/// Idle duration attached to `Page`-basis withdrawal frames (matches upstream
/// `PRESENCE_ACTIVE_SECONDS = 60`).
pub(crate) const PRESENCE_ACTIVE_SECONDS: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClaimMeta {
    active: bool,
    connection_level: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PresenceScope {
    gateway_url: Option<String>,
    profile: String,
}

/// Handle for a dispatched `client.activity` RPC awaiting settlement.
pub(crate) struct DispatchedReport {
    pub(crate) token: u64,
    pub(crate) generation: u64,
    pub(crate) rx: async_channel::Receiver<Result<Value, String>>,
}

/// Owner-scoped `client.activity` state embedded in `LiveState` (never global).
///
/// Wraps [`PresenceTracker`] with a monotonic epoch, active-claim bookkeeping for
/// safe withdrawals, scope tracking for per-agent socket switches, and generation
/// counters that fence late RPC settlements and scheduled retry timers.
#[derive(Clone, Debug, Default)]
pub(crate) struct PresenceState {
    tracker: PresenceTracker,
    last_input: Option<Instant>,
    last_pointer: Option<gpui::Point<gpui::Pixels>>,
    epoch: Option<Instant>,
    generation: u64,
    retry_generation: u64,
    last_connection_generation: Option<u64>,
    active_scope: Option<PresenceScope>,
    confirmed_claim: Option<ClaimMeta>,
    in_flight_claim: Option<(u64, ClaimMeta)>,
    last_caps: PresenceCapabilities,
}

impl PresenceState {
    /// Clears dedupe, retry, and active-claim state on disconnect or capability drop,
    /// keeping the internal token and generation counters monotonic.
    pub(crate) fn reset(&mut self) {
        self.tracker.reset();
        self.generation = self.generation.wrapping_add(1);
        self.retry_generation = self.retry_generation.wrapping_add(1);
        self.last_connection_generation = None;
        self.active_scope = None;
        self.confirmed_claim = None;
        self.in_flight_claim = None;
        self.last_caps = PresenceCapabilities::default();
    }

    /// Returns a cleared offline state with bumped generation counters so any
    /// in-flight settlements or retry timers are fenced off after `reset_for_offline`.
    pub(crate) fn for_offline(&self) -> Self {
        Self {
            generation: self.generation.wrapping_add(1),
            retry_generation: self.retry_generation.wrapping_add(1),
            ..Self::default()
        }
    }

    /// Records the RPC settlement for `token` at monotonic time `now`.
    ///
    /// Returns the next retry delay in milliseconds when a transient failure stays
    /// within [`PresenceTracker`]'s retry budget (`2s`, `4s`, `8s`, max 3 retries).
    pub(crate) fn record_settlement(
        &mut self,
        token: u64,
        result: Result<Value, String>,
        now: Instant,
    ) -> Option<u64> {
        let claim = self
            .in_flight_claim
            .and_then(|(t, meta)| (t == token).then_some(meta));
        if claim.is_some() {
            self.in_flight_claim = None;
        }
        match result {
            Ok(_) => {
                self.tracker.record_success(token);
                if let Some(meta) = claim {
                    self.confirmed_claim = meta.active.then_some(meta);
                }
                None
            }
            Err(message) => {
                let code = parse_rpc_error_code(&message);
                let now_ms = self.now_ms(now);
                self.tracker.record_failure(token, code, now_ms)
            }
        }
    }

    fn now_ms(&mut self, now: Instant) -> u64 {
        let origin = *self.epoch.get_or_insert(now);
        u64::try_from(now.saturating_duration_since(origin).as_millis()).unwrap_or(u64::MAX)
    }

    fn has_active_claim(&self) -> bool {
        self.confirmed_claim.is_some_and(|meta| meta.active)
            || self.in_flight_claim.is_some_and(|(_, meta)| meta.active)
    }

    fn sync_scope(&mut self, connection_generation: u64, scope: PresenceScope) {
        if self.last_connection_generation != Some(connection_generation)
            || self.active_scope.as_ref() != Some(&scope)
        {
            self.reset();
            self.last_connection_generation = Some(connection_generation);
            self.active_scope = Some(scope);
        }
    }

    fn sync_capabilities(&mut self, caps: PresenceCapabilities) {
        let had_activity = self.last_caps.client_activity;
        self.last_caps = caps;
        if !caps.client_activity {
            if had_activity
                || self.confirmed_claim.is_some()
                || self.in_flight_claim.is_some()
                || self.tracker.next_retry_at_ms().is_some()
                || self.tracker.retry_attempts() > 0
            {
                self.tracker.reset();
                self.generation = self.generation.wrapping_add(1);
                self.retry_generation = self.retry_generation.wrapping_add(1);
                self.confirmed_claim = None;
                self.in_flight_claim = None;
            }
            return;
        }
        self.tracker.sync_capabilities(caps);
        if !caps.client_activity_connection {
            if self
                .confirmed_claim
                .is_some_and(|meta| meta.connection_level)
            {
                self.confirmed_claim = None;
            }
            if self
                .in_flight_claim
                .is_some_and(|(_, meta)| meta.connection_level)
            {
                self.in_flight_claim = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tracker(&self) -> &PresenceTracker {
        &self.tracker
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(crate) fn has_active_claim_for_test(&self) -> bool {
        self.has_active_claim()
    }
}

/// The OS clock may lag behind typing in the foreground window. Without a
/// system clock only this window's own visible input counts.
#[derive(Clone, Copy)]
struct Evidence {
    basis: ClientActivityBasis,
    idle: f64,
    focused: bool,
}

impl Evidence {
    fn sample(system: Option<f64>, page: Option<Instant>, now: Instant, focused: bool) -> Self {
        let age = page.map(|at| now.saturating_duration_since(at).as_secs_f64());
        let (basis, idle) = match system {
            Some(seconds) => (
                ClientActivityBasis::System,
                age.filter(|_| focused).map_or(seconds, |s| s.min(seconds)),
            ),
            None => (
                ClientActivityBasis::Page,
                age.unwrap_or(PRESENCE_ACTIVE_SECONDS),
            ),
        };
        Self {
            basis,
            idle,
            focused,
        }
    }
}

/// Record only the instant. A synthetic pointer move after a repaint at
/// the same position must not keep an unattended window active.
pub(crate) fn listen(root: Div, cx: &mut Context<WingsWorkspace>) -> Div {
    fn input(ws: &mut WingsWorkspace, window: &Window) {
        if window.is_visible() {
            ws.live.presence.last_input = Some(Instant::now());
        }
    }
    root.capture_key_down(cx.listener(|ws, _, w, _| input(ws, w)))
        .capture_any_mouse_down(cx.listener(|ws, _, w, _| input(ws, w)))
        .on_scroll(cx.listener(|ws, _, w, _| input(ws, w)))
        .on_mouse_move(cx.listener(|ws, e: &gpui::MouseMoveEvent, w, _| {
            if ws.live.presence.last_pointer.replace(e.position) != Some(e.position) {
                input(ws, w);
            }
        }))
}

fn withdrawal_params(basis: ClientActivityBasis) -> ClientActivityParams {
    ClientActivityParams {
        sessions: Vec::new(),
        idle_seconds: PRESENCE_ACTIVE_SECONDS,
        basis,
        can_alert: Some(false),
        away: false,
    }
}

fn build_activity_params(
    evidence: Evidence,
    session_id: Option<String>,
    caps: PresenceCapabilities,
    has_active_claim: bool,
) -> Option<(ClientActivityParams, ClaimMeta)> {
    if evidence.focused && evidence.idle < PRESENCE_ACTIVE_SECONDS {
        if let Some(id) = session_id {
            return Some((
                ClientActivityParams {
                    sessions: vec![id],
                    idle_seconds: evidence.idle,
                    basis: evidence.basis,
                    can_alert: Some(true),
                    away: false,
                },
                ClaimMeta {
                    active: true,
                    connection_level: false,
                },
            ));
        }
        if caps.client_activity_connection {
            return Some((
                ClientActivityParams {
                    sessions: Vec::new(),
                    idle_seconds: evidence.idle,
                    basis: evidence.basis,
                    can_alert: Some(true),
                    away: false,
                },
                ClaimMeta {
                    active: true,
                    connection_level: true,
                },
            ));
        }
    }
    has_active_claim.then(|| {
        (
            withdrawal_params(evidence.basis),
            ClaimMeta {
                active: false,
                connection_level: false,
            },
        )
    })
}

fn active_session_id(client: &Client, pane_visible: bool) -> Option<String> {
    if !pane_visible || !client.is_online() {
        return None;
    }
    let tab = client.tabs.get(client.selected)?;
    if tab.profile != client.profile()
        || client.phase_for(tab) != wings_protocol::core::Phase::Online
        || client.opening_tab(tab.view_id)
        || tab.retry
    {
        return None;
    }
    let id = tab.chat.id.trim();
    if id.is_empty() || id.chars().count() > CLIENT_ACTIVITY_MAX_SESSION_ID_LEN {
        return None;
    }
    Some(id.to_owned())
}

fn strip_code_prefix(message: &str, code: &str) -> bool {
    let Some(rest) = message.trim_start().strip_prefix(code) else {
        return false;
    };
    rest.is_empty() || rest.starts_with([':', ' ', '\t', ')', ']'])
}

/// Best-effort recovery of non-retryable JSON-RPC codes (`-32601`, `4000`, `4001`)
/// from the error string forwarded by `wings-protocol`'s transport layer (which
/// drops the numeric `error.code` field).
pub(crate) fn parse_rpc_error_code(message: &str) -> Option<i64> {
    let mut trimmed = message;
    while let Some(stripped) = trimmed.strip_suffix(ADMITTED_NOTHING) {
        trimmed = stripped;
    }
    let trimmed = trimmed.trim();
    if trimmed.is_empty()
        || trimmed == "Request not sent"
        || trimmed.ends_with("outcome unknown")
        || trimmed.ends_with("outcome unknown (gateway)")
    {
        return None;
    }
    if strip_code_prefix(trimmed, "-32601") {
        return Some(-32_601);
    }
    if strip_code_prefix(trimmed, "4000") {
        return Some(4_000);
    }
    if strip_code_prefix(trimmed, "4001") {
        return Some(4_001);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("method not found")
        || lower.contains("method-not-found")
        || lower.contains("unknown method")
        || lower.contains("no such method")
        || lower.contains("unsupported method")
        || lower.contains("method not supported")
        || lower.contains("-32601")
    {
        return Some(-32_601);
    }
    if lower.starts_with("invalid params for client.activity:")
        || lower.contains("unknown key")
        || lower.contains("unknown param")
    {
        return Some(4_000);
    }
    if lower == "invalid_params"
        || lower.starts_with("invalid_params:")
        || lower == "invalid params"
        || lower.starts_with("invalid params:")
    {
        return Some(4_001);
    }
    None
}

/// Evaluates [`PresenceTracker`] and dispatches `client.activity` through `client`
/// when online, supported, and not deduplicated or backed off.
fn dispatch_client_presence(
    client: &mut Client,
    state: &mut PresenceState,
    connection_generation: u64,
    pane_visible: bool,
    evidence: Evidence,
    now: Instant,
) -> Option<DispatchedReport> {
    if !client.is_online() {
        state.reset();
        return None;
    }
    let scope = PresenceScope {
        gateway_url: client.gateway_url().map(str::to_owned),
        profile: client.profile().to_owned(),
    };
    state.sync_scope(connection_generation, scope);
    let caps = PresenceCapabilities {
        client_activity: client.supports_client_activity(),
        client_activity_connection: client.supports_client_activity_connection(),
    };
    state.sync_capabilities(caps);
    if !caps.client_activity {
        return None;
    }
    let session_id = active_session_id(client, pane_visible);
    if evidence.focused
        && evidence.idle >= PRESENCE_ACTIVE_SECONDS
        && state.tracker.claims(session_id.as_deref())
    {
        return None;
    }
    let Some((params, meta)) =
        build_activity_params(evidence, session_id, caps, state.has_active_claim())
    else {
        if state.tracker.next_retry_at_ms().is_some() {
            state.retry_generation = state.retry_generation.wrapping_add(1);
        }
        return None;
    };
    let now_ms = state.now_ms(now);
    let PresenceSendDecision::Send(token) = state.tracker.prepare_send(caps, &params, now_ms)
    else {
        return None;
    };
    let Some(rx) = client.report_client_activity_if_supported(&params) else {
        state.reset();
        return None;
    };
    state.in_flight_claim = Some((token, meta));
    state.retry_generation = state.retry_generation.wrapping_add(1);
    Some(DispatchedReport {
        token,
        generation: state.generation,
        rx,
    })
}

fn is_test_isolated() -> bool {
    os_keychain_denied() || real_web_view_denied() || wings_platform::real_web_view_denied()
}

fn is_offline_workspace(ws: &WingsWorkspace) -> bool {
    !ws.is_live_mode()
        || ws.connection_mode != ConnectionMode::Connected
        || ws.options.fixture_mode
        || ws.options.state_preset.is_some()
        || ws.options.headless_smoke
}

fn schedule_retry(
    ws: &mut WingsWorkspace,
    connection_generation: u64,
    presence_generation: u64,
    delay_ms: u64,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    ws.live.presence.retry_generation = ws.live.presence.retry_generation.wrapping_add(1);
    let retry_generation = ws.live.presence.retry_generation;
    let delay = Duration::from_millis(delay_ms);
    cx.spawn_in(window, async move |weak, cx| {
        cx.background_executor().timer(delay).await;
        let _ = weak.update_in(cx, |this, window, cx| {
            if this.is_stale_conn(connection_generation)
                || this.live.presence.generation != presence_generation
                || this.live.presence.retry_generation != retry_generation
            {
                return;
            }
            on_sync(this, window, cx);
        });
    })
    .detach();
}

/// Evaluates and dispatches `client.activity` for `ws` with explicit window flags
/// and monotonic timestamp `now`, returning `true` when an RPC was sent.
pub(crate) fn sync_workspace_at(
    ws: &mut WingsWorkspace,
    visible: bool,
    focused: bool,
    now: Instant,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    if is_offline_workspace(ws) || !cx.has_global::<Pcg>() {
        ws.live.presence.reset();
        return false;
    }
    let conn_gen = ws.live.connection_generation;
    let pane_visible = visible && ws.shell.active_nav.is_native();
    let system = if is_test_isolated() {
        None
    } else {
        wings_platform::idle::seconds()
    };
    let evidence = Evidence::sample(system, ws.live.presence.last_input, now, visible && focused);
    let presence = &mut ws.live.presence;
    let dispatched = cx.update_global::<Pcg, _>(|g, _| {
        dispatch_client_presence(&mut g.0, presence, conn_gen, pane_visible, evidence, now)
    });
    let Some(report) = dispatched else {
        return false;
    };
    let presence_gen = report.generation;
    let token = report.token;
    let rx = report.rx;
    cx.spawn_in(window, async move |weak, cx| {
        let outcome = rx.recv().await;
        let _ = weak.update_in(cx, |this, window, cx| {
            if this.is_stale_conn(conn_gen) || this.live.presence.generation != presence_gen {
                return;
            }
            let Ok(result) = outcome else {
                this.live.presence.reset();
                return;
            };
            if let Some(delay_ms) =
                this.live
                    .presence
                    .record_settlement(token, result, Instant::now())
            {
                schedule_retry(this, conn_gen, presence_gen, delay_ms, window, cx);
            }
        });
    })
    .detach();
    true
}

/// Synchronizes `client.activity` after `sync_from_client` when online and not
/// suppressed by offline or test isolation guards.
pub(crate) fn on_sync(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let seen = crate::hud::seen(ws, window, cx);
    let focused = crate::hud::focused(window, cx);
    on_window_state_with(ws, seen, focused, window, cx);
}

/// Periodic housekeeping hook invoked from `poll_live_housekeeping`.
pub(crate) fn tick(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    on_sync(ws, window, cx);
}

/// Synchronizes `client.activity` when the window's activation state changes.
pub(crate) fn on_window_state(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let seen = crate::hud::seen(ws, window, cx);
    let focused = crate::hud::focused(window, cx);
    on_window_state_with(ws, seen, focused, window, cx);
}

/// Synchronizes `client.activity` using explicit `visible` and `focused` flags.
pub(crate) fn on_window_state_with(
    ws: &mut WingsWorkspace,
    visible: bool,
    focused: bool,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if is_test_isolated() {
        return;
    }
    let _ = sync_workspace_at(ws, visible, focused, Instant::now(), window, cx);
}

#[cfg(test)]
#[path = "presence_glue_tests.rs"]
mod tests;
