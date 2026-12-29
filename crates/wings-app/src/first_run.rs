//! First-run connection chooser and startup gating controller.
//!
//! Mirrors `apps/desktop/src/components/desktop-install-overlay.tsx`,
//! `desktop-install-local-card.ts`, and `remote-setup/*` (baseline `6ecdb1f` +
//! `HEAD` diff on `use-remote-oauth.ts`).

#[path = "first_run_cloud.rs"]
pub(super) mod cloud;
#[path = "first_run_local.rs"]
pub mod local;
#[path = "first_run_recover.rs"]
mod recover;
#[path = "first_run_remote.rs"]
mod remote;
#[path = "first_run_ssh.rs"]
mod ssh;
#[path = "first_run_startup.rs"]
mod startup;
#[path = "first_run_view.rs"]
mod view;

use crate::connect_card::LAST_CONNECTION_FILE;
use crate::globals::{LocalBackendGlobal, ProtocolClientGlobal};
use crate::live_client::redact_display_url;
use crate::runtime::sanitize_error_message;
use crate::upstream::connection_store;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_actions::session_actions::image_lightbox as lightbox;
use gpui::{
    App, AppContext, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable, ParentElement,
    ScrollHandle, Window,
};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use wings_composer::{ComposerInput, ComposerInputEvent};
use wings_i18n::first_run as copy;
use wings_i18n::generated::strings;
use wings_platform::app_log;
use wings_platform::hermes_home::PlatformKind;
use wings_protocol::api::Connection;
use wings_protocol::core::Phase;
use wings_protocol::credentials::{CryptoBackend, os_keychain_denied};
use wings_protocol::local_gateway::{EnsureOutcome, clear_if_origin_differs, clear_local_gateway};
use wings_protocol::login::Attempt;
use wings_protocol::remote_probe::{AuthProvider, ProbeResult, TestResult};
use wings_protocol::remote_ws_probe::{test_remote_connection_with_ws, test_ssh_connection};
use wings_webview::guards::real_web_view_denied;

pub use local::{
    ChildKiller, ChildWaiter, GATEWAY_ENSURE_TIMEOUT, INSTALL_DOCS_URL, LocalBackendCandidate,
    LocalBackendManager, LocalInstallState, LocalProcessRunner, OsProcessRunner, ProcessOutput,
    ProcessSpec, detect_local_backend_with, ensure_local_gateway_blocking, install_command_for,
    local_process_denied, platform_label,
};
use recover::finish_local_ensure;
pub(crate) use recover::{
    allow_local_recovery, cancel_local_start, recover_lost_local, start_saved_local_startup,
    sync_setup_mode,
};
pub use remote::coerce_remote_url_scheme;
pub(crate) use remote::{
    cancel, derive_provider_shape, go_back, on_url_changed, open_remote, submit,
};
pub(crate) use startup::{handle_key_down, try_restore_or_start_local};

type WsCx<'a> = Context<'a, WingsWorkspace>;

/// Active screen inside the first-run setup overlay.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FirstRunScreen {
    #[default]
    Choice,
    Remote,
    OneTimeInstall,
}

/// Auto-probe lifecycle for the remote Machine URL input.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProbeStatus {
    #[default]
    Idle,
    Probing,
    Done,
    Error,
}

/// Remote authentication mode selected by auto-probe.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RemoteAuthMode {
    #[default]
    Token,
    OAuth,
}

/// The exact form a check runs for. Its answer counts only while the form still says the same.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct RemotePayloadKey {
    pub(crate) url: String,
    pub(crate) auth_mode: RemoteAuthMode,
    pub(crate) token: String,
    pub(crate) oauth_connected: bool,
}

impl fmt::Debug for RemotePayloadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemotePayloadKey")
            .field("url", &redact_display_url(&self.url))
            .field("auth_mode", &self.auth_mode)
            .field("has_token", &!self.token.is_empty())
            .field("oauth_connected", &self.oauth_connected)
            .finish()
    }
}

/// Filesystem paths used for first-run persistence (overridable in tests).
#[derive(Clone)]
pub struct PersistPaths {
    pub cred_dir: PathBuf,
    pub last_path: PathBuf,
    pub conn_dir: PathBuf,
    pub setup_mode_path: PathBuf,
    pub keychain: Option<Arc<dyn CryptoBackend>>,
}

impl PersistPaths {
    pub fn in_dir(dir: &Path, keychain: Option<Arc<dyn CryptoBackend>>) -> Self {
        Self {
            cred_dir: dir.to_path_buf(),
            last_path: dir.join(LAST_CONNECTION_FILE),
            conn_dir: dir.to_path_buf(),
            setup_mode_path: dir.join(local::SETUP_MODE_FILE),
            keychain,
        }
    }
}

/// Injectable I/O boundary for first-run detection, local startup, remote probe/test,
/// and external docs links.
pub trait FirstRunBackend: Send + Sync {
    fn detect_local(&self) -> Result<(LocalInstallState, Option<String>), String>;
    fn ensure_local(
        &self,
        manager: &Arc<LocalBackendManager>,
        candidate: &LocalBackendCandidate,
        hermes_home: Option<&str>,
    ) -> Result<EnsureOutcome, String>;
    fn probe_remote(&self, url: &str) -> ProbeResult;
    /// Runs a browser sign-in until the user comes back or it is cancelled.
    fn sign_in(&self, attempt: &Attempt) -> Result<Connection, String>;
    fn test_remote(&self, url: &str, oauth: bool, token: &str) -> Result<TestResult, String>;
    /// Checks an SSH machine opened at the loopback address `url`.
    fn test_ssh(&self, url: &str) -> Result<(), String>;
    fn open_docs(&self, url: &str) -> Result<(), String>;
}

/// Production [`FirstRunBackend`] wired to `wings-protocol` and `local`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealFirstRunBackend;

impl FirstRunBackend for RealFirstRunBackend {
    fn detect_local(&self) -> Result<(LocalInstallState, Option<String>), String> {
        local::detect_local_backend_live()
    }

    fn ensure_local(
        &self,
        manager: &Arc<LocalBackendManager>,
        candidate: &LocalBackendCandidate,
        hermes_home: Option<&str>,
    ) -> Result<EnsureOutcome, String> {
        ensure_local_gateway_blocking(manager, candidate, hermes_home)
    }

    fn probe_remote(&self, url: &str) -> ProbeResult {
        if is_isolated() && !url.starts_with("http://") {
            return ProbeResult {
                base_url: url.to_owned(),
                error: Some("Remote connection probes are disabled in isolated mode.".to_owned()),
                ..ProbeResult::default()
            };
        }
        wings_protocol::remote_probe::probe_remote_auth(url, &[])
    }

    fn sign_in(&self, attempt: &Attempt) -> Result<Connection, String> {
        if is_isolated() {
            return Err(strings::SETTINGS_GATEWAY_SIGN_IN_FAILED.to_owned());
        }
        attempt.run()
    }

    fn test_remote(&self, url: &str, oauth: bool, token: &str) -> Result<TestResult, String> {
        if is_isolated() && !url.starts_with("http://") {
            return Err("Remote connection probes are disabled in isolated mode.".to_owned());
        }
        test_remote_connection_with_ws(url, oauth, token, &[])
    }

    fn test_ssh(&self, url: &str) -> Result<(), String> {
        if is_isolated() {
            return Err(wings_i18n::host_bridge::ISOLATED.to_owned());
        }
        test_ssh_connection(url)
    }

    fn open_docs(&self, url: &str) -> Result<(), String> {
        crate::upstream::open_external_url(url).map_err(|e| e.to_string())
    }
}

/// Per-window first-run connection chooser state.
pub struct FirstRunState {
    pub(crate) open: bool,
    pub(crate) screen: FirstRunScreen,
    pub(crate) configured: bool,
    pub focus: FocusHandle,
    pub url_input: Entity<ComposerInput>,
    pub token_input: Entity<ComposerInput>,
    pub(crate) choice_focus_idx: usize,
    pub(crate) other_ways: bool,
    pub(crate) cloud: cloud::FirstRunCloud,
    pub(crate) install_focus_idx: usize,
    pub(crate) local_state: LocalInstallState,
    pub(crate) local_hermes_home: Option<String>,
    pub(crate) local_detecting: bool,
    pub(crate) local_starting: bool,
    /// The local card was clicked before detection answered.
    pub(crate) local_waiting: bool,
    pub(crate) local_error: Option<String>,
    pub(crate) copied_command: bool,
    pub(crate) detect_seq: u64,
    pub(crate) local_seq: u64,
    pub(crate) local_autostart: bool,
    pub(crate) recover_after: Option<Instant>,
    pub(crate) recover_tries: u32,
    pub(crate) target_seq: u64,
    pub(crate) test_seq: u64,
    pub(crate) login_seq: u64,
    pub(crate) probe_status: ProbeStatus,
    pub(crate) probe_providers: Vec<AuthProvider>,
    pub(crate) auth_mode: RemoteAuthMode,
    pub(crate) auth_resolved: bool,
    pub(crate) oauth_connected: bool,
    pub(crate) oauth_connection: Option<Connection>,
    pub(crate) signing_in: bool,
    /// The machine is being asked how to sign in, or its connection is being checked.
    pub(crate) testing: bool,
    /// The loopback address of the SSH machine being checked.
    pub(crate) ssh_url: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) scroll_handle: ScrollHandle,
    pub(crate) backend: Arc<dyn FirstRunBackend>,
    pub(crate) persist_override: Option<PersistPaths>,
    pub(crate) subs_bound: bool,
}

impl FirstRunState {
    pub fn new(cx: &mut WsCx<'_>) -> Self {
        let url_input = cx.new(|cx| {
            ComposerInput::new(strings::INSTALL_REMOTE_URL_PLACEHOLDER, true, cx)
                .with_primary_selection()
        });
        let token_input = cx.new(|cx| {
            let mut input = ComposerInput::new(strings::INSTALL_PASTE_SESSION_TOKEN, true, cx)
                .with_primary_selection();
            input.set_masked(true);
            input
        });
        Self::closed(url_input, token_input, cx.focus_handle())
    }

    pub(crate) fn inactive(&self) -> Self {
        Self::closed(
            self.url_input.clone(),
            self.token_input.clone(),
            self.focus.clone(),
        )
    }
    fn closed(
        url_input: Entity<ComposerInput>,
        token_input: Entity<ComposerInput>,
        focus: FocusHandle,
    ) -> Self {
        Self {
            open: false,
            screen: FirstRunScreen::Choice,
            configured: false,
            focus,
            url_input,
            token_input,
            choice_focus_idx: 0,
            other_ways: false,
            cloud: cloud::FirstRunCloud::default(),
            install_focus_idx: 0,
            local_state: LocalInstallState::default(),
            local_hermes_home: None,
            local_detecting: false,
            local_starting: false,
            local_waiting: false,
            local_error: None,
            copied_command: false,
            detect_seq: 0,
            local_seq: 0,
            local_autostart: false,
            recover_after: None,
            recover_tries: 0,
            target_seq: 0,
            test_seq: 0,
            login_seq: 0,
            probe_status: ProbeStatus::Idle,
            probe_providers: Vec::new(),
            auth_mode: RemoteAuthMode::Token,
            auth_resolved: false,
            oauth_connected: false,
            oauth_connection: None,
            signing_in: false,
            testing: false,
            ssh_url: None,
            error: None,
            scroll_handle: ScrollHandle::new(),
            backend: Arc::new(RealFirstRunBackend),
            persist_override: None,
            subs_bound: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn screen(&self) -> FirstRunScreen {
        self.screen
    }

    pub fn set_screen_for_preview(&mut self, screen: FirstRunScreen, installed: bool) {
        self.detect_seq = self.detect_seq.wrapping_add(1);
        self.local_detecting = false;
        self.open = true;
        self.screen = screen;
        self.local_state = if installed {
            LocalInstallState::Installed {
                active_root: "/srv/hermes/hermes-agent".to_owned(),
                backend: LocalBackendCandidate::Command {
                    command: "/srv/hermes/bin/hermes".to_owned(),
                    root: None,
                },
            }
        } else {
            LocalInstallState::None {
                active_root: "/srv/hermes/hermes-agent".to_owned(),
            }
        };
    }

    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        if !self.open {
            return false;
        }
        let focused = window.focused(cx);
        focused.as_ref() == Some(&self.focus)
            || focused.as_ref() == Some(&self.url_input.read(cx).focus_handle(cx))
            || focused.as_ref() == Some(&self.token_input.read(cx).focus_handle(cx))
    }

    pub(crate) fn current_url(&self, cx: &App) -> String {
        let raw = self.url_input.read(cx).text();
        ssh::address(raw).map_or_else(
            || coerce_remote_url_scheme(raw),
            |host| format!("{}{host}", ssh::SCHEME),
        )
    }

    pub(crate) fn current_token(&self, cx: &App) -> String {
        self.token_input.read(cx).text().trim().to_owned()
    }

    pub(crate) fn payload_key(&self, cx: &App) -> RemotePayloadKey {
        RemotePayloadKey {
            url: self.current_url(cx),
            auth_mode: self.auth_mode,
            token: if self.auth_mode == RemoteAuthMode::Token {
                self.current_token(cx)
            } else {
                String::new()
            },
            oauth_connected: self.auth_mode == RemoteAuthMode::OAuth && self.oauth_connected,
        }
    }

    /// Something runs for the form as it is; another press must not start it twice.
    pub(crate) fn busy(&self) -> bool {
        self.signing_in || self.testing
    }

    /// Drops a check that still runs: its answer belongs to an older form.
    pub(crate) fn invalidate_test(&mut self) {
        self.test_seq = self.test_seq.wrapping_add(1);
        self.testing = false;
        self.error = None;
        if self.ssh_url.take().is_some() {
            wings_protocol::ssh_remote::keep_only(None);
        }
    }

    pub(crate) fn invalidate_target(&mut self) {
        self.target_seq = self.target_seq.wrapping_add(1);
        self.login_seq = self.login_seq.wrapping_add(1);
        self.probe_status = ProbeStatus::Idle;
        self.probe_providers.clear();
        self.auth_resolved = false;
        self.signing_in = false;
        self.oauth_connected = false;
        self.oauth_connection = None;
        self.invalidate_test();
    }

    pub(crate) fn active_persist_paths(&self) -> Option<PersistPaths> {
        if let Some(paths) = &self.persist_override {
            return Some(paths.clone());
        }
        if is_isolated() {
            return None;
        }
        let dir = app_log::config_dir()?;
        let conn_dir = connection_store::default_dir().unwrap_or_else(|| dir.clone());
        Some(PersistPaths {
            last_path: dir.join(LAST_CONNECTION_FILE),
            setup_mode_path: dir.join(local::SETUP_MODE_FILE),
            cred_dir: dir,
            conn_dir,
            keychain: None,
        })
    }
}

pub(crate) fn is_isolated() -> bool {
    wings_platform::real_web_view_denied() || real_web_view_denied() || os_keychain_denied()
}

pub(crate) fn setup_mode_path_live() -> Option<PathBuf> {
    if is_isolated() {
        return None;
    }
    Some(app_log::config_dir()?.join(local::SETUP_MODE_FILE))
}

pub(crate) fn spawn_bg<T: Send + 'static>(
    _name: &str,
    win: &mut Window,
    cx: &mut WsCx<'_>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut WingsWorkspace, Option<T>, &mut Window, &mut WsCx<'_>) + 'static,
) {
    let task = cx.background_executor().spawn(async move { work() });
    cx.spawn_in(win, async move |weak, cx| {
        let out = task.await;
        let _ = weak.update_in(cx, |ws, w, cx| done(ws, Some(out), w, cx));
    })
    .detach();
}

fn local_manager(cx: &App) -> Arc<LocalBackendManager> {
    cx.try_global::<LocalBackendGlobal>()
        .map(|g| Arc::clone(&g.0))
        .unwrap_or_else(|| Arc::new(LocalBackendManager::default()))
}

/// Terminates any tracked local Hermes child processes and clears local gateway registration.
pub fn shutdown_local_backend(cx: &mut App) {
    if cx.has_global::<LocalBackendGlobal>() {
        cx.global::<LocalBackendGlobal>().0.shutdown();
    } else {
        clear_local_gateway();
    }
}

pub(crate) fn bind_inputs(ws: &mut WingsWorkspace, win: &Window, cx: &mut WsCx<'_>) {
    if std::mem::replace(&mut ws.first_run.subs_bound, true) {
        return;
    }
    let url_sub = cx.subscribe_in(
        &ws.first_run.url_input.clone(),
        win,
        |ws, _, ev, w, cx| match ev {
            ComposerInputEvent::Changed(_) => on_url_changed(ws, w, cx),
            ComposerInputEvent::Submit(_) => submit(ws, w, cx),
            ComposerInputEvent::Escape => go_back(ws, w, cx),
            _ => {}
        },
    );
    let tok_sub = cx.subscribe_in(
        &ws.first_run.token_input.clone(),
        win,
        |ws, _, ev, w, cx| match ev {
            ComposerInputEvent::Changed(_) => {
                ws.first_run.invalidate_test();
                cx.notify();
            }
            ComposerInputEvent::Submit(_) => submit(ws, w, cx),
            ComposerInputEvent::Escape => go_back(ws, w, cx),
            _ => {}
        },
    );
    ws._subscriptions.push(url_sub);
    ws._subscriptions.push(tok_sub);
}

/// Returns `true` when the first-run overlay is both open and still unconfigured
/// (never occludes an active, connecting, or already-saved gateway session).
pub(crate) fn is_effectively_open(ws: &WingsWorkspace) -> bool {
    ws.first_run.open
        && ws.connection_mode == ConnectionMode::Disconnected
        && ws.live.saved_connection.is_none()
        && ws.gateway_url.is_none()
}

fn should_show_chooser(ws: &WingsWorkspace, cx: &App) -> bool {
    let already_online = cx
        .try_global::<ProtocolClientGlobal>()
        .is_some_and(|g| g.0.phase == Phase::Online);
    ws.is_live_mode()
        && !ws.options.fixture_mode
        && ws.options.fixture_path.is_none()
        && ws.options.state_preset.is_none()
        && ws.options.gateway_url.is_none()
        && !ws.first_run.configured
        && ws.live.saved_connection.is_none()
        && ws.gateway_url.is_none()
        && ws.connection_mode == ConnectionMode::Disconnected
        && !already_online
}

/// Opens the first-run chooser on startup when nothing is configured.
pub(crate) fn open_if_unconfigured(
    ws: &mut WingsWorkspace,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) -> bool {
    bind_inputs(ws, win, cx);
    if !should_show_chooser(ws, cx) {
        ws.first_run.configured = true;
        return false;
    }
    open_chooser(ws, win, cx);
    true
}

/// Opens the first-run chooser on `Choice` and starts background local detection.
pub fn open_chooser(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    bind_inputs(ws, win, cx);
    ws.first_run.open = true;
    ws.first_run.screen = FirstRunScreen::Choice;
    ws.first_run.choice_focus_idx = 0;
    ws.first_run.other_ways = false;
    ws.first_run.cloud.reset();
    ws.first_run.local_error = None;
    let focus = ws.first_run.focus.clone();
    win.focus(&focus, cx);
    start_local_detect(ws, false, win, cx);
    cx.notify();
}

pub(crate) fn on_connect_started(ws: &mut WingsWorkspace, conn: &Connection) {
    ws.first_run.configured = true;
    ws.first_run.open = false;
    if ws.first_run.signing_in {
        ws.live.login.cancel();
    }
    cloud::cancel_pending_only(ws);
    ws.first_run.cloud.reset();
    // A check that still runs must not replace this connection.
    ws.first_run.invalidate_target();
    cancel_local_start(ws);
    clear_if_origin_differs(&conn.url);
}

pub(crate) fn start_local_detect(
    ws: &mut WingsWorkspace,
    from_retry: bool,
    win: &mut Window,
    cx: &mut WsCx<'_>,
) {
    ws.first_run.detect_seq = ws.first_run.detect_seq.wrapping_add(1);
    let seq = ws.first_run.detect_seq;
    ws.first_run.local_detecting = true;
    ws.first_run.local_error = None;
    let backend = Arc::clone(&ws.first_run.backend);
    spawn_bg(
        "wings-local-detect",
        win,
        cx,
        move || backend.detect_local(),
        move |ws, out, w, cx| {
            if ws.first_run.detect_seq != seq {
                return;
            }
            ws.first_run.local_detecting = false;
            let waiting = std::mem::take(&mut ws.first_run.local_waiting);
            match out {
                Some(Ok((state, home))) => {
                    let installed = state.is_installed();
                    ws.first_run.local_state = state;
                    ws.first_run.local_hermes_home = home;
                    if from_retry
                        && installed
                        && ws.first_run.screen == FirstRunScreen::OneTimeInstall
                    {
                        ws.first_run.screen = FirstRunScreen::Choice;
                        ws.first_run.choice_focus_idx = 1;
                    }
                    if waiting && is_effectively_open(ws) {
                        click_local_card(ws, w, cx);
                    }
                }
                Some(Err(err)) => {
                    ws.first_run.local_error = Some(sanitize_error_message(&err, &[]));
                }
                None => {}
            }
            cx.notify();
        },
    );
}

pub(crate) fn click_local_card(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    if ws.first_run.local_starting {
        return;
    }
    if ws.first_run.local_detecting {
        ws.first_run.local_waiting = true;
        return cx.notify();
    }
    let LocalInstallState::Installed { backend: cand, .. } = ws.first_run.local_state.clone()
    else {
        ws.first_run.screen = FirstRunScreen::OneTimeInstall;
        ws.first_run.install_focus_idx = 0;
        ws.first_run.copied_command = false;
        let focus = ws.first_run.focus.clone();
        win.focus(&focus, cx);
        cx.notify();
        return;
    };
    ws.first_run.local_starting = true;
    ws.first_run.local_error = None;
    ws.first_run.local_seq = ws.first_run.local_seq.wrapping_add(1);
    let seq = ws.first_run.local_seq;
    let backend = Arc::clone(&ws.first_run.backend);
    let manager = local_manager(cx);
    let home = ws.first_run.local_hermes_home.clone();
    spawn_bg(
        "wings-local-ensure",
        win,
        cx,
        move || backend.ensure_local(&manager, &cand, home.as_deref()),
        move |ws, out, w, cx| {
            if ws.first_run.local_seq != seq {
                return;
            }
            ws.first_run.local_starting = false;
            match out {
                Some(Ok(outcome)) => finish_local_ensure(ws, outcome, true, w, cx),
                Some(Err(err)) => {
                    ws.first_run.local_error = Some(sanitize_error_message(&err, &[]));
                    cx.notify();
                }
                None => {
                    ws.first_run.local_error = Some(copy::LOCAL_START_UNAVAILABLE.to_owned());
                    cx.notify();
                }
            }
        },
    );
    cx.notify();
}

pub(crate) fn copy_install_command(ws: &mut WingsWorkspace, cx: &mut WsCx<'_>) {
    let cmd = install_command_for(PlatformKind::current());
    cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_owned()));
    ws.first_run.copied_command = true;
    cx.notify();
}

const FULL_DESKTOP_URL: &str = "https://hermesagent.com/desktop";

pub(crate) fn toggle_other_ways(ws: &mut WingsWorkspace, cx: &mut WsCx<'_>) {
    ws.first_run.other_ways = !ws.first_run.other_ways;
    if !ws.first_run.other_ways && ws.first_run.choice_focus_idx > 1 {
        ws.first_run.choice_focus_idx = 1;
    }
    cx.notify();
}

pub(crate) fn open_external_url(ws: &mut WingsWorkspace, url: &str, cx: &mut WsCx<'_>) {
    let backend = Arc::clone(&ws.first_run.backend);
    let address = url.to_owned();
    let target = address.clone();
    crate::open_failed::launch_in(
        ws,
        cx,
        move || backend.open_docs(&target),
        move |ws, result, cx| {
            if let Err(err) = result.unwrap_or_else(|| Err("Browser unavailable".into())) {
                ws.push_open_external_failure(&address, &err, cx);
            }
        },
    );
}

pub(crate) fn click_run_locally(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    if ws.first_run.local_state.is_installed() {
        click_local_card(ws, win, cx);
    } else {
        open_external_url(ws, FULL_DESKTOP_URL, cx);
    }
}

pub(crate) fn view_install_docs(ws: &mut WingsWorkspace, cx: &mut WsCx<'_>) {
    open_external_url(ws, INSTALL_DOCS_URL, cx);
}

pub(crate) fn retry_local_detect(ws: &mut WingsWorkspace, win: &mut Window, cx: &mut WsCx<'_>) {
    ws.first_run.copied_command = false;
    start_local_detect(ws, true, win, cx);
    cx.notify();
}

/// Attaches the deferred first-run overlay to `root` when open, then records render perf.
pub(crate) fn finish_render(
    ws: &mut WingsWorkspace,
    root: Div,
    theme: &wings_ui::Theme,
    window: &Window,
    cx: &mut WsCx<'_>,
) -> Div {
    let root = ws.attach_composer_modal(root, theme, cx);
    let root = ws.attach_inline_preview(root, theme, cx);
    let root = lightbox::attach_diagram(ws, root, theme, window, cx);
    let root = lightbox::attach_lightbox(ws, root, theme, cx);
    let root = if is_effectively_open(ws) {
        root.child(view::render(ws, theme, window, cx))
    } else {
        root
    };
    let root = root.children(wings_ui::field_menu::render(theme, window, cx));
    let root = crate::window_controls_glue::attach(ws, root, theme, window);
    let root = crate::focus_return::attach_key_guard(root, cx);
    crate::bootstrap::start_marks::drawn(ws, window, cx);
    crate::bootstrap::perf_log::on_render(root)
}

#[cfg(test)]
#[path = "first_run_tests.rs"]
mod tests;
