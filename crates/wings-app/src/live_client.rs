//! Live `core::Client` event pump, REST refresh, auto-connect, and browser login.
use crate::connect_card::{
    LOG_CONNECTED, LOG_CONNECTING, LastConnection, log_connection_event, log_disconnected,
    resolve_card_url,
};
use crate::globals::{ProtocolClientGlobal as Pcg, RuntimeGlobal};
use crate::live_bridge::plugin_chrome_bridge::clear as clear_plugin_chrome;
use crate::live_project::{cache, live_project_glue as glue, project_window};
use crate::live_project_rows::{sidebar_filter as sf, subagent_delegate_sync as delegate_sync};
pub use crate::live_rest::ProfileAppearance;
use crate::live_rest::shared_runtime;
pub(crate) use crate::runtime::{
    dial_client, extract_loopback_addr, gateway_bridge_mode, redact_display_url,
};
use crate::server_label as sl;
use crate::upstream::SharedHttpProxy;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::session_actions::{connection_notice_glue, prompt_history_glue};
use gpui::{BorrowAppContext, Context, Window};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use wings_overview::model::RoutineRowModel;
use wings_protocol::api::Connection;
use wings_protocol::core::{Client, Decision, Model, Phase};
use wings_protocol::credentials::os_keychain_denied;
use wings_protocol::sidebar_model::{PortalProject, SidebarSession};
use wings_protocol::{local_attach, login};
use wings_shell::model::{NavDestination, StatusBarModel, ToastItem, ToastTone};
#[path = "agent_attention_glue.rs"]
pub(crate) mod attention;
#[path = "fleet_roster_fetch.rs"]
pub(crate) mod fleet_roster_fetch;
#[path = "live_client_helpers.rs"]
pub(crate) mod helpers;
#[path = "live_pump.rs"]
pub(crate) mod live_pump;
#[path = "media_fetch.rs"]
pub(crate) mod media_fetch;
#[cfg(test)]
#[path = "refetch_tests.rs"]
pub(crate) mod refetch_tests;
#[path = "resume_selection.rs"]
pub(crate) mod resume_selection;
#[path = "live_client_state.rs"]
mod state;
#[path = "stream_gate.rs"]
pub(crate) mod stream_gate;
#[path = "live_client_sync.rs"]
pub(crate) mod sync;
#[path = "tool_progress_glue.rs"]
pub(crate) mod tool_progress;
use fleet_roster_fetch::fleet_sidebar_glue as fleet_sb;
#[cfg(test)]
pub(crate) use helpers::merge_left_phase;
use helpers::{active_project, history_snapshot, presence_glue, selected_status_view};
pub(crate) use helpers::{direct_conn, format_history_log, should_log_phase_disconnected};
const STATUS_TICK_INTERVAL: Duration = Duration::from_secs(5);
pub(crate) const VERSION_RETRY_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const PROJECT_SESSIONS_LIMIT: usize = 25;
pub(crate) const CONNECTING_TOAST_ID: &str = "gw-connecting";
/// Per-window live gateway caches and connection-flow state.
#[derive(Default)]
pub struct LiveState {
    pub(crate) tray: crate::notif_items::account::Tray,
    pub cached_projects: HashMap<String, Vec<PortalProject>>,
    pub cached_project_sessions: HashMap<(String, String), Vec<SidebarSession>>,
    pub fetched_project_sessions: HashSet<(String, String)>,
    pub cached_pinned: HashMap<String, HashSet<String>>,
    pub cached_routines: HashMap<String, Vec<RoutineRowModel>>,
    pub cached_appearances: HashMap<String, ProfileAppearance>,
    pub cached_avatar_assets: HashMap<String, Option<String>>,
    pub(crate) media_thumbs: media_fetch::MediaThumbCache,
    pub(crate) media_viewport: media_fetch::viewport::MediaViewportState,
    pub(crate) display_status: crate::live_project::display::DisplayStatusCache,
    pub(crate) fetched_appearances: bool,
    pub(crate) appearances_in_flight: bool,
    pub cached_profile_usage: HashMap<String, usize>,
    pub(crate) server_version: Option<String>,
    pub(crate) server_version_in_flight: bool,
    pub(crate) server_version_retry_at: Option<Instant>,
    pub(crate) last_history_errors: HashMap<u64, &'static str>,
    pub(crate) navigate_to_chats_on_online: bool,
    pub approval_decisions: HashMap<String, Decision>,
    pub clarify_decisions: HashMap<String, Decision>,
    pub model_lookup: HashMap<String, Model>,
    pub tab_view_ids: HashMap<String, u64>,
    pub(crate) pins_to_restore: Vec<u64>,
    pub(crate) splits: Option<Box<crate::window_tabs::splits::Layout>>,
    pub(crate) pane_inputs: Option<Box<crate::workspace::chat_host::work::Cache>>,
    pub(crate) split_menu: Option<Box<crate::window_tabs::splits::entry::menu::Menu>>,
    pub(crate) layout_editor: Option<Box<crate::layout_editor::State>>,
    pub active_effort_binding: Option<u64>,
    pub last_phase: Option<Phase>,
    pub last_timeline_rev: Option<(u64, u64, u64)>,
    pub(crate) last_projection_key: Option<u64>,
    pub(crate) last_roster_snapshot: Option<(Value, Value)>,
    pub cached_fleet_roster: Option<wings_protocol::fleet_roster::FleetRoster>,
    pub(crate) fleet_roster_fetched_at: Option<Instant>,
    pub(crate) fleet_roster_in_flight: bool,
    pub(crate) pending_fleet_profile: Option<String>,
    pub last_retry_id: Option<u64>,
    pub local_setup: local_attach::Setup,
    pub login: login::Login,
    pub connect_busy: bool,
    pub connect_error: Option<String>,
    pub http_client: SharedHttpProxy,
    pub fetched_profiles: HashSet<String>,
    pub(crate) main_sidebar_epoch: Option<[u8; 16]>,
    pub(crate) projects_fetch_seq: HashMap<String, u64>,
    pub(crate) next_project_session_req: u64,
    pub(crate) project_session_req: HashMap<(String, String), u64>,
    pub in_flight_pr: HashSet<String>,
    pub in_flight_linear: HashSet<String>,
    pub pump_started: bool,
    pub(crate) status_pump_started: bool,
    pub(crate) multi_window_pinned: bool,
    /// Open tabs that another window shows ([`crate::window_tabs`]).
    pub(crate) tabs_elsewhere: HashSet<u64>,
    pub(crate) connection_generation: u64,
    pub(crate) last_status_bar_open: Option<bool>,
    pub(crate) last_status_view: Option<(u64, u64)>,
    pub(crate) saved_connection: Option<LastConnection>,
    pub(crate) cached_recovery_reason: Option<(u64, String)>,
    pub(crate) dirty_refresh: glue::DirtyRefresh,
    pub(crate) later: crate::saved_sidebar::Later,
    pub(crate) composer_autopredict_disabled: bool,
    pub(crate) subagent_polls: crate::subagent_glue::SubagentPollState,
    pub(crate) delegate_poll_at: Option<delegate_sync::DelegatePollStamp>,
    pub(crate) presence: presence_glue::PresenceState,
    pub(crate) error_report: crate::error_report::ErrorReport,
    pub(crate) linked_chats: crate::linked_chats::Asked,
    pub(crate) chip_menu: bool,
    pub(crate) connection_setup: Option<crate::connection_glue::Setup>,
    pub(crate) prompt_history: prompt_history_glue::PromptHistoryState,
    pub(crate) project_cache: cache::ProjectCache,
    pub(crate) stream: stream_gate::StreamGate,
    pub(crate) reactions_written: Option<crate::reactions_glue::Written>,
    pub(crate) host_labels: sl::HostLabelMap,
    /// Counts the times the pointer came to or left an agent.
    pub(crate) pointed: u64,
    pub(crate) projects_rpc: crate::project_rpcs_ext::ProjectRpcState,
    pub(crate) menu_focus: crate::status_menu::MenuFocus,
    pub(crate) folder_picker: Option<crate::folder_picker::FolderPicker>,
    pub(crate) narrow: crate::narrow_glue::NarrowGlue,
    pub(crate) secret_prompts: crate::secret_prompt_modal::SecretPromptUi,
    pub(crate) announcer: crate::announcements::Announcer,
    pub(crate) free_tier_check: crate::free_tier_check::FreeTierCheck,
    pub(crate) chat_searches: crate::chat_search::ChatSearches,
    pub(crate) agent_meta: crate::agent_meta_glue::AgentMetaState,
    pub(crate) copy_scope: resume_selection::CopyScope,
    pub(crate) status_hold: crate::status_hold::StatusHold,
}
impl WingsWorkspace {
    pub(crate) fn is_live_mode(&self) -> bool {
        self.connection_mode != ConnectionMode::Fixture
    }
    pub(crate) fn is_stale_conn(&self, epoch: u64) -> bool {
        self.live.connection_generation != epoch
            || self.connection_mode != ConnectionMode::Connected
    }
    pub(crate) fn init_live_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection_mode == ConnectionMode::Fixture {
            return;
        }
        self.configure_connect_inputs(cx);
        self.start_live_pump(window, cx);
        self.ensure_bridge_pump(window, cx);
        self.try_auto_connect(window, cx);
    }
    /// Spawns the app-owned GPUI event pump draining `RuntimeGlobal` wakes into `ProtocolClientGlobal`.
    pub fn start_live_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::subagent_glue::ensure_window_observer(self, window, cx);
        crate::status_stack_glue::bg_sync::ensure_window_observer(self, window, cx);
        let has_rt = cx
            .try_global::<RuntimeGlobal>()
            .is_some_and(|rt| rt.handle().is_some());
        if !has_rt || !cx.has_global::<Pcg>() {
            return;
        }
        if !self.live.pump_started {
            self.live.pump_started = true;
            live_pump::ensure_started(cx);
        }
        if !self.live.status_pump_started {
            self.live.status_pump_started = true;
            stream_gate::follow_visibility(window, cx);
            cx.spawn_in(window, async move |weak, cx| {
                let mut delay = STATUS_TICK_INTERVAL;
                loop {
                    cx.background_executor().timer(delay).await;
                    let next = weak.update_in(cx, |this, window, cx| {
                        if !this.is_live_mode() {
                            this.live.status_pump_started = false;
                            return None;
                        }
                        if this.poll_live_housekeeping(window, cx) {
                            live_pump::sync_for_window(this, window, cx, false);
                        }
                        let next_delay = if crate::hud::seen(this, window, cx) {
                            let raw = crate::workspace::chat_host::tick_interval(this, cx);
                            if raw <= Duration::from_secs(1) {
                                let now = cx.background_executor().now();
                                let min_gap = raw.saturating_sub(Duration::from_millis(100));
                                wings_ui::anim::snap_delay_to_slot(window, cx, raw, min_gap)
                                    .saturating_duration_since(now)
                                    .max(Duration::from_millis(50))
                            } else {
                                raw
                            }
                        } else {
                            sync::HIDDEN_TICK_INTERVAL
                        };
                        Some(next_delay)
                    });
                    match next {
                        Ok(Some(d)) => delay = d,
                        _ => break,
                    }
                }
            })
            .detach();
        }
    }
    fn try_auto_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.has_global::<Pcg>() {
            return;
        }
        if let Some(url) = self.options.gateway_url.clone() {
            let var = self.options.token_env.as_deref();
            let tok = var.and_then(|v| std::env::var(v).ok()).unwrap_or_default();
            self.connect_connection(direct_conn(url, tok), window, cx);
        } else if let Some(saved) = crate::default_agent::startup_connection(self, window, cx) {
            crate::bootstrap::start_marks::mark("sign-in read");
            self.connect_connection(saved, window, cx);
        }
    }
    pub(crate) fn active_card_token(&self, cx: &Context<Self>) -> String {
        self.token_input.read(cx).text().trim().to_owned()
    }
    pub(crate) fn schedule_client_tick(
        &self,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Client) -> bool + 'static,
    ) {
        cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(delay).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let live = this.is_live_mode() && cx.has_global::<Pcg>();
                if live && cx.update_global::<Pcg, _>(|g, _| f(&mut g.0)) {
                    live_pump::sync_for_window(this, window, cx, true);
                }
            });
        })
        .detach();
    }
    fn set_local_attach_error(&mut self, cx: &mut Context<Self>) {
        if let local_attach::State::Failed(msg) = self.live.local_setup.state() {
            self.live.connect_error = Some(self.sanitize_toast_err(msg, cx).unwrap_or_default());
            cx.notify();
        }
    }
    /// Initiates a connection from the Connect card's URL and session token inputs.
    pub fn connect_from_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = resolve_card_url(self.gateway_input.read(cx).text());
        let token = self.active_card_token(cx);
        self.live.connect_error = None;
        let err = |this: &mut Self, msg: &str, cx: &mut Context<Self>| {
            this.live.connect_error = Some(msg.to_owned());
            cx.notify();
        };
        if !cx.has_global::<Pcg>() {
            let msg = "No gateway runtime is active (running in offline mode).";
            return err(self, msg, cx);
        }
        if self.maybe_probe_remote_auth(&url, &token, window, cx) {
            return;
        }
        if let Some(addr) = extract_loopback_addr(&url)
            && !token.is_empty()
            && !os_keychain_denied()
        {
            let (attempt, rt) = match self.live.take_local_attach(&addr, token, shared_runtime()) {
                Ok(pair) => pair,
                Err(Some(m)) => return err(self, m, cx),
                Err(None) => return self.set_local_attach_error(cx),
            };
            self.gateway_url = Some(redact_display_url(&url));
            let epoch = glue::bump_connection_generation(self);
            self.live.connect_busy = true;
            let (tx, rx) = async_channel::bounded(1);
            rt.spawn(async move {
                let _ = tx.send(attempt.run().await).await;
            });
            cx.spawn_in(window, async move |weak, cx| {
                let outcome = rx.recv().await;
                let _ = weak.update_in(cx, |this, win, cx| {
                    if this.live.connection_generation != epoch {
                        return;
                    }
                    this.live.connect_busy = false;
                    if let Ok(done) = outcome {
                        if let Some(conn) = this.live.local_setup.finish(done) {
                            this.connect_connection(conn, win, cx);
                        } else {
                            this.set_local_attach_error(cx);
                        }
                    } else {
                        this.live.local_setup.cancel();
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        self.connect_connection(direct_conn(url, token), window, cx);
    }
    pub(crate) fn seed_live_status_bar(&self, c: &Client) -> StatusBarModel {
        let mut bar = sl::build_status_bar(c, &self.workspace.host_label, &self.live.host_labels);
        let s = &self.shell;
        let open = s.status_bar_open && s.context_usage_panel.is_some();
        bar.route_allowance_now_ms = s.status_bar.route_allowance_now_ms.filter(|_| open);
        bar.plugin_status_items = s.status_bar.plugin_status_items.clone();
        bar
    }
    fn next_live_status_bar(&self, c: &Client) -> StatusBarModel {
        let (mut bar, b) = (self.seed_live_status_bar(c), &self.shell.status_bar);
        let (prev, ver) = (b.branch.as_deref(), self.live.server_version.as_deref());
        let on = self.connection_mode == ConnectionMode::Connected;
        glue::apply_live_status_bar(&mut bar, c, prev, ver, on);
        bar
    }
    /// Synchronizes `Client::status_tick` and the rendered status bar.
    pub fn sync_status_bar(&mut self, cx: &mut Context<Self>) {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return;
        }
        let open = self.shell.context_usage_shown();
        let saved = live_pump::pin_window_view(self, cx);
        let (mut next, view, hold_in) = cx.update_global::<Pcg, _>(|g, _| {
            g.0.status_tick(open);
            (
                self.next_live_status_bar(&g.0),
                selected_status_view(&g.0),
                crate::status_hold::input_from(self, &g.0),
            )
        });
        live_pump::restore_window_view(saved, cx);
        let scope = self.live.status_hold.reconcile(&hold_in, &mut next);
        (self.live.last_status_bar_open, self.live.last_status_view) = (Some(open), view);
        if self.shell.status_bar != next || self.shell.status_bar_scope != scope {
            let (prev_m, prev_s) = (self.shell.status_bar.clone(), self.shell.status_bar_scope);
            self.shell.status_bar = next;
            self.shell.status_bar_scope = scope;
            crate::workspace::cached_panes::notify_status_bar_if_changed(self, &prev_m, prev_s, cx);
        }
    }
    /// Requests a refreshed model catalog from the live gateway.
    pub(crate) fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let on = self.connection_mode == ConnectionMode::Connected && cx.has_global::<Pcg>();
        if on {
            let Some(saved) = self.pin_picker_view(cx) else {
                return;
            };
            cx.update_global::<Pcg, _>(|g, _| g.0.load_models_refresh(true));
            Self::restore_picker_view(saved, cx);
            self.push_toast("Refreshing models", None, ToastTone::Neutral);
        } else if self.is_live_mode() {
            let msg = Some("Connect to a gateway to refresh models.".to_owned());
            self.push_toast("Refresh models", msg, ToastTone::Neutral);
        } else {
            return;
        }
        cx.notify();
    }
    /// Dials `conn` through `ProtocolClientGlobal` without marking it connected yet.
    pub fn connect_connection(&mut self, conn: Connection, w: &mut Window, cx: &mut Context<Self>) {
        crate::first_run::on_connect_started(self, &conn);
        let display_url = redact_display_url(&conn.url);
        connection_notice_glue::hang_up_for_same_backend(self, &conn, w, cx);
        connection_notice_glue::prepare_connect_redial(self, &conn, cx);
        self.secondary.upstream().cancel_pending_connect();
        glue::sync_connection_id(&mut self.workspace, self.secondary.upstream(), &conn);
        self.cancel_rename_session(Some(w), cx);
        (self.delete, self.shell.context_usage_panel) = (None, None);
        clear_plugin_chrome(&mut self.shell);
        self.cancel_voice();
        self.secondary.upstream().set_connection(None);
        self.gateway_url = Some(display_url.clone());
        if self.connection_mode == ConnectionMode::Fixture {
            self.connection_mode = ConnectionMode::Disconnected;
        }
        self.start_live_pump(w, cx);
        if !cx.has_global::<Pcg>() {
            self.shell.dismiss_toast(CONNECTING_TOAST_ID);
            let msg = Some("Start with --gateway <url> to connect.".to_owned());
            self.push_toast("Offline mode", msg, ToastTone::Warning);
            cx.notify();
            return;
        }
        log_connection_event(LOG_CONNECTING);
        cx.update_global::<Pcg, _>(|g, _| dial_client(&mut g.0, conn.clone()));
        wings_protocol::ssh_remote::keep_only(Some(&conn.url));
        crate::saved_sidebar::show(self, &conn, w, cx);
        if self.connection_mode == ConnectionMode::Connecting {
            let mut toast = ToastItem::new(CONNECTING_TOAST_ID, "Connecting", ToastTone::Neutral);
            toast.message = Some(self.live.host_labels.connecting_toast(&conn, display_url));
            self.shell.push_toast(toast);
        }
        cx.notify();
    }
    /// Drains queued transport events, runs housekeeping, and re-projects the UI.
    pub fn receive_live_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_live_mode() {
            return;
        }
        if let Some((had, left, has_rt)) = live_pump::drain_into_client(cx) {
            live_pump::apply_drained(self, had, left, has_rt, false, window, cx);
        }
    }
    pub(crate) fn record_collapsed_drop(&mut self, left: Phase, has_rt: bool) {
        let (prev, mode) = (self.live.last_phase, LiveState::mode_from_phase(left));
        if prev == Some(Phase::Online) {
            (self.live.last_phase, self.connection_mode) = (Some(left), mode);
            clear_plugin_chrome(&mut self.shell);
            cache::clear_online_ui(&mut self.live, &mut self.shell, &mut self.workspace);
            crate::voice_ctrl::cancel_if_disconnected(self);
        }
        if matches!(left, Phase::Setup | Phase::Lost) && prev != Some(left) {
            self.on_phase_disconnected(has_rt, left, prev);
        }
    }
    fn on_phase_disconnected(&mut self, has_rt: bool, phase: Phase, prev: Option<Phase>) {
        self.live.navigate_to_chats_on_online = false;
        self.live.cached_avatar_assets.retain(|_, v| v.is_some());
        self.live.media_thumbs.on_disconnect();
        self.live.media_viewport.on_disconnect();
        self.secondary.upstream().forget_defaults();
        self.live.projects_rpc.on_disconnect(phase);
        self.image_lightbox.clear();
        clear_plugin_chrome(&mut self.shell);
        cache::clear_disconnect_ui(&mut self.live, &mut self.shell, &mut self.workspace, phase);
        if should_log_phase_disconnected(has_rt, phase, prev) {
            log_disconnected(self.live.connect_error.as_deref());
        }
    }
    pub(crate) fn runtime_wake(cx: &Context<Self>) -> Option<crate::runtime::Wake> {
        let h = cx.try_global::<RuntimeGlobal>()?.handle()?;
        Some(h.inbox().wake.clone())
    }
    pub(crate) fn poll_live_housekeeping(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !cx.has_global::<Pcg>() {
            return false;
        }
        let (wake_handle, open) = (Self::runtime_wake(cx), self.shell.context_usage_shown());
        let polled_hist = wake_handle.is_some();
        let saved = live_pump::pin_window_view(self, cx);
        let visible = crate::hud::seen(self, w, cx);
        let b = self.poll_pending_bot_open(w, cx);
        if visible {
            let _ = self.poll_teammate_waits(cx);
        }
        let now = Instant::now();
        self.live
            .project_cache
            .saved_projections
            .prune_expired(crate::live_project::reuse::saved_projection::system_now_epoch_s());
        crate::system_power::read_battery(now, cx);
        let voice = crate::voice_ctrl::active_dictation_count(cx) > 0;
        let (retry, fail, mut next_bar, view, dirty, hold_in) =
            cx.update_global::<Pcg, _>(|g, _| {
                let c = &mut g.0;
                c.read_when_shown(now);
                c.warm_slash_catalog();
                c.note_voice(voice);
                c.rest_idle_agents(now);
                c.status_tick(open);
                let f = c.poll_files();
                let (b, lb) = (history_snapshot(c), cache::history_loading_digest(c));
                if let Some(wake) = wake_handle {
                    c.poll_history(move || wake.signal());
                }
                let changed =
                    f || b != history_snapshot(c) || lb != cache::history_loading_digest(c);
                let (bar, r) = (self.next_live_status_bar(c), c.retry_timer());
                // Only the transport knows when a create actually leaves a
                // socket shared with a file. Never arm a second timer on enqueue.
                let fl = c.take_create_failures();
                let hi = crate::status_hold::input_from(self, c);
                (r, fl, bar, selected_status_view(c), changed, hi)
            });
        self.live.project_cache.record_history_poll_if(polled_hist);
        let scope = self.live.status_hold.reconcile(&hold_in, &mut next_bar);
        (self.live.last_status_bar_open, self.live.last_status_view) = (Some(open), view);
        if self.shell.status_bar != next_bar || self.shell.status_bar_scope != scope {
            let (prev_m, prev_s) = (self.shell.status_bar.clone(), self.shell.status_bar_scope);
            self.shell.status_bar = next_bar;
            self.shell.status_bar_scope = scope;
            crate::workspace::cached_panes::notify_status_bar_if_changed(self, &prev_m, prev_s, cx);
        }
        connection_notice_glue::arm_retry_timer(self, retry, w, cx);
        crate::busy_mode_glue::tick(self, w, cx);
        for reason in &fail {
            let safe = self.sanitize_toast_err(reason, cx).unwrap_or_default();
            self.push_toast("Chat unavailable", Some(safe), ToastTone::Danger);
        }
        self.sync_live_attachments(cx);
        if visible {
            self.maybe_fetch_server_version(w, cx);
            let _ = sync::revalidate_if_due_at(self, true, now, None, w, cx);
            sync::repair::tick_at(self, true, now, None, w, cx);
        }
        attention::tick_at(self, visible, Instant::now(), None, w, cx);
        glue::drain_dirty_changes(self, false, w, cx);
        crate::subagent_glue::tick_polls(self, w, cx);
        crate::status_stack_glue::bg_sync::tick(self, w, cx);
        delegate_sync::tick(self, w, cx);
        crate::workspace::chat_host::tick(self, w, cx);
        presence_glue::tick(self, w, cx);
        crate::agent_meta_glue::tick(self, w, cx);
        let changed = b || dirty || sf::take_pending_archived_wake(&self.live) || !fail.is_empty();
        live_pump::restore_window_view(saved, cx);
        changed
    }
    fn surface_history_errors(&mut self, errors: Vec<(u64, &'static str)>) {
        for err in cache::log_new_history_errors(&mut self.live.last_history_errors, errors) {
            let msg = Some(err.to_owned());
            self.push_toast("History unavailable", msg, ToastTone::Warning);
        }
    }
    /// Re-projects `ProtocolClientGlobal` state and refreshes sidecars on online/profile switch.
    pub(crate) fn sync_from_client(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_from_client_inner(window, cx, true);
    }
    pub(crate) fn sync_from_client_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        poll: bool,
    ) {
        if !self.is_live_mode() || !cx.has_global::<Pcg>() {
            return;
        }
        if self.chat_owner.is_some() {
            if self.project_bound_pane(cx) {
                cx.notify();
            }
            return;
        }
        stream_gate::caught_up(self);
        let open = self.shell.context_usage_shown();
        let view = selected_status_view(&cx.global::<Pcg>().0);
        let dirty = cache::status_view_dirty(&self.live, open, view);
        let wake = Self::runtime_wake(cx);
        let (has_runtime, wake) = (wake.is_some(), poll.then_some(wake).flatten());
        if dirty || wake.is_some() {
            let woke = wake.is_some();
            self.live.project_cache.record_history_poll_if(woke);
            cx.update_global::<Pcg, _>(|g, _| {
                if dirty {
                    g.0.status_tick(open);
                }
                if let Some(w) = wake {
                    g.0.poll_history(move || w.signal());
                }
            });
            if dirty {
                (self.live.last_status_bar_open, self.live.last_status_view) = (Some(open), view);
            }
        }
        let (card_tok, sec_tok) = if cx.global::<Pcg>().0.home_phase() == Phase::Lost {
            (self.active_card_token(cx), self.secondary.active_secret())
        } else {
            Default::default()
        };
        let (mode, phase, active_profile, rest_account, gw_url, lost_reason, setup_err) = {
            let c = &cx.global::<Pcg>().0;
            let lost = glue::lost_connect_error(&mut self.live, c, [&card_tok, &sec_tok]);
            let te = c.tabs.get(c.selected).map_or("", |t| t.error.trim());
            let setup = (c.phase == Phase::Setup && !te.is_empty())
                .then(|| self.sanitize_toast_err(te, cx))
                .flatten();
            let at = c.home_phase();
            let (m, p) = (LiveState::mode_from_phase(at), c.home_profile().to_owned());
            let r = c.home_rest_account();
            let u = c.gateway_url().map(redact_display_url);
            (m, at, p, r, u, lost, setup)
        };
        let (prev_phase, prev_prof) = (
            self.live.last_phase,
            crate::remote_tabs::home_profile(self).to_owned(),
        );
        (self.live.last_phase, self.connection_mode) = (Some(phase), mode);
        if mode != ConnectionMode::Connecting {
            self.shell.dismiss_toast(CONNECTING_TOAST_ID);
        }
        self.workspace.sidebar.host_status = glue::host_status_for_mode(mode);
        if let Some(url) = gw_url.clone() {
            self.gateway_url = Some(url);
        } else if phase == Phase::Setup && !self.live.connect_busy {
            self.gateway_url = None;
        }
        if let Some(reason) = lost_reason {
            self.live.connect_error = Some(reason);
        } else if phase == Phase::Online {
            self.live.connect_error = None;
        } else if let Some(err) = setup_err.filter(|_| self.live.connect_error.is_none()) {
            self.live.connect_error = Some(err);
        }
        connection_notice_glue::sync_recovery_hooks(self, window, cx);
        let drop_conn = prev_phase != Some(phase) && matches!(phase, Phase::Setup | Phase::Lost);
        let stay = prev_phase == Some(phase) && prev_prof == active_profile;
        self.shell.context_usage_panel = self.shell.context_usage_panel.filter(|_| stay);
        if prev_phase != Some(phase) {
            if phase == Phase::Online {
                if !has_runtime {
                    log_connection_event(LOG_CONNECTED);
                }
                self.persist_online_connection(rest_account.as_ref(), cx);
                self.secondary.upstream().set_connection(rest_account);
                self.secondary.notify_connection_changed(cx);
                cache::clear_reconnect_caches(&mut self.live, &self.workspace, gw_url.as_deref());
            } else if matches!(phase, Phase::Setup | Phase::Lost) {
                self.on_phase_disconnected(has_runtime, phase, prev_phase);
                if phase == Phase::Setup {
                    self.secondary.upstream().set_connection(None);
                    self.secondary.notify_connection_changed(cx);
                }
            } else {
                self.live.presence.reset();
                self.live.project_cache.clear();
            }
        } else if phase == Phase::Online && prev_prof != active_profile {
            self.live.project_cache.clear();
            self.secondary.upstream().set_connection(rest_account);
        }
        glue::picker_usage_glue::sync_picker_lifecycle(self, cx);
        self.sync_profile_switch_indicator(window, cx);
        let look = crate::workspace::cached_panes::ChatLook::of(self, prev_phase);
        let prev_bar = (self.shell.status_bar.clone(), self.shell.status_bar_scope);
        let history_errors = {
            sl::sync_live(&mut self.live, self.secondary.upstream());
            crate::pin_sync_glue::on_sync(self, cx);
            crate::window_tabs::before_projection(self, cx);
            glue::reapply_cached_avatar_assets(&mut self.live);
            cx.update_global::<Pcg, _>(|g, _| resume_selection::project(self, &mut g.0));
            let g = &cx.global::<Pcg>().0;
            crate::teammate_waits_glue::agent_open::sync_focus(self, g);
            crate::bootstrap::perf_log::check_live_session_ready(g, &self.workspace);
            let bar = &mut self.shell.status_bar;
            let ver = self.live.server_version.as_deref();
            glue::apply_live_status_bar(bar, g, None, ver, mode == ConnectionMode::Connected);
            let hold_in = crate::status_hold::input_for(
                &self.workspace,
                self.gateway_url.as_deref(),
                &self.live,
                &self.shell,
                g,
            );
            let scope = self
                .live
                .status_hold
                .reconcile(&hold_in, &mut self.shell.status_bar);
            self.shell.status_bar_scope = scope;
            let err = |t: &wings_protocol::core::Tab| t.history.error.map(|e| (t.view_id, e));
            g.tabs.iter().filter_map(err).collect()
        };
        if self.shell.status_bar != prev_bar.0 || self.shell.status_bar_scope != prev_bar.1 {
            crate::workspace::cached_panes::notify_status_bar_if_changed(
                self,
                &prev_bar.0,
                prev_bar.1,
                cx,
            );
        }
        sync::older::sync_sidebar(self, cx);
        // If a second agent reconnects first, its profile reads use a temporary key. When
        // the main socket returns the shared cache changes keys, but the front agent stays
        // Online. Rejoin the new cache once rather than waiting for a tab switch.
        if phase == Phase::Online {
            let client = &cx.global::<Pcg>().0;
            let main = client.main_sidebar_epoch();
            let epoch = main.unwrap_or(*client.sidebar_epoch.as_bytes());
            // A window's first projection may already have valid reads from its siblings.
            let previous = self.live.main_sidebar_epoch.replace(epoch);
            if main.is_some()
                && previous.is_some_and(|old| old != epoch)
                && self.live.fetched_profiles.contains(&active_profile)
            {
                crate::shell_links::refresh_inbox(self, &active_profile, false, window, cx);
                // A sibling may be synchronizing us. Project reads snapshot its edit
                // counters, so wait until that window is off the update stack.
                let profile = active_profile.clone();
                cx.defer_in(window, move |ws, w, cx| {
                    if cx.global::<Pcg>().0.main_sidebar_epoch() == Some(epoch)
                        && crate::remote_tabs::home_profile(ws) == profile
                    {
                        sync::refresh_projects_tree(ws, &profile, false, w, cx);
                    }
                });
            }
        }
        sync::inbox::read_missing(self, window, cx);
        crate::shell_links::sync_badges(self, cx);
        crate::rail_glue::sync(self, window, cx);
        if drop_conn {
            if phase == Phase::Lost {
                self.secondary.upstream().suspend();
            } else {
                self.secondary.upstream().set_connection(None);
            }
            sync::clear_shared(cx);
        }
        glue::sync_roster_snapshot(self, window, cx);
        if gw_url.is_some() {
            crate::theme_glue::follow_agent(self, cx);
        }
        crate::secondary::bridge_push_glue::sync_workspace_scope(self, cx);
        crate::link_preview_glue::sync_owner(self, cx);
        self.surface_history_errors(history_errors);
        crate::status_card::after_projection(self, cx);
        crate::voice_ctrl::cancel_if_disconnected(self);
        crate::workspace::sounds_glue::on_sync(self, cx);
        crate::live_bridge::native_notify::poll_pending_activate(self, window, cx);
        crate::text_prefs::sync_font(cx);
        let handoffs = cx.global::<Pcg>().0.handoffs.drain();
        self.start_handoffs(handoffs, cx);
        self.sync_live_turns(cx);
        crate::workspace::chat_host::sync(self, cx);
        crate::workspace::chat_host::hand_over_focus(self, window, cx);
        prompt_history_glue::on_phase_change(self, phase, cx);
        if phase == Phase::Online && prev_phase != Some(Phase::Online) {
            let nav = std::mem::take(&mut self.live.navigate_to_chats_on_online);
            if nav && self.shell.active_nav == NavDestination::Settings {
                let prof = cx.global::<Pcg>().0.profile().to_owned();
                crate::live_bridge::native_notify::accept_switch_nav(
                    cx.entity_id(),
                    &prof,
                    NavDestination::Chats,
                    cx,
                );
                self.navigate_to(NavDestination::Chats, Instant::now(), window, cx);
            }
            let reading = !nav && self.focus.is_focused(window) && resume_selection::reading(self);
            if self.shell.active_nav.is_native()
                && !reading
                && !crate::menu_gate::any_blocking_surface(self, window, cx)
            {
                self.focus_composer(window, cx);
            }
            self.live.server_version_retry_at = None;
            self.secondary.upstream().forget_defaults();
            self.live.presence.reset();
            if sync::claim_fleet_roster_reconnect(self, cx) {
                fleet_roster_fetch::refresh_fleet_roster_if_stale(self, window, cx, true);
            }
            crate::subagent_glue::on_connected(self, window, cx);
            crate::status_stack_glue::bg_sync::on_connected(self, cx);
            sync::older::recheck_after_gap(self, None, window, cx);
            sync::rest::check_list(self, None, window, cx);
        }
        crate::status_stack_glue::bg_sync::on_sync(self, window, cx);
        if phase == Phase::Online {
            crate::subagent_glue::on_sync(self, window, cx);
            presence_glue::on_sync(self, window, cx);
            self.maybe_fetch_server_version(window, cx);
            let fresh = !self.live.fetched_profiles.contains(&active_profile);
            let front = crate::remote_tabs::pause(cx);
            let done = fleet_sb::on_online(self, &active_profile, window, cx);
            if !done {
                glue::drain_dirty_changes(self, fresh, window, cx);
            }
            crate::remote_tabs::resume(self, front, cx);
            if done {
                return;
            }
        }
        tool_progress::sync_slots(self, true, cx);
        let media_changed = media_fetch::sync_attachment_images(self, &cx.global::<Pcg>().0);
        media_fetch::maybe_fetch_media_thumbs(self, cx);
        crate::saved_sidebar::on_sync(self, window, cx);
        let look = (!media_changed).then_some(look);
        crate::workspace::cached_panes::redraw_after_sync(self, look, phase, cx);
    }
    fn maybe_fetch_server_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        sync::maybe_fetch_server_version(self, window, cx);
    }
}
