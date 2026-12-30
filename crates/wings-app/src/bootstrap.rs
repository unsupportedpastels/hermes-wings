//! Minimal themed bootstrap window shell and production startup helpers.
//!
//! Provides [`register_production_keychain`], [`init_app_log`],
//! [`window_options_for_size`], [`resolve_webapp_dir`], [`resolve_fonts_dir`],
//! and [`open_main_window`] (hosting [`WingsWorkspace`]), while keeping
//! [`BootstrapRoot`] and [`ConnectionStub`] for lightweight smoke coverage.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    Action, App, AppContext, Bounds, Context, FocusHandle, Focusable, IntoElement, KeyBinding,
    NativeView, ParentElement, Pixels, Render, SharedString, Styled, TaskExt, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, point, px, size,
};
use wings_icons::generated::Icon;
use wings_platform::app_log;
use wings_platform::keychain::OsKeychainBackend;
use wings_protocol::core::Phase;
use wings_protocol::credentials as creds;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size, font_weight, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{dot, icon_sized};
use wings_ui::theme::font_weight_from_u16;
use wings_ui::window::{MAC_LIGHT_X, MAC_LIGHT_Y};

use crate::fixture_loader::{LoadedWorkspace, preset_viewport};
pub use crate::fonts::resolve_fonts_dir;
use crate::globals::{ProtocolClientGlobal, WingsAppGlobals, webview_count};
use crate::window_bounds;
use crate::workspace::WingsWorkspace;
use crate::{APP_DISPLAY_NAME, APP_VERSION, ConnectionMode, RuntimeOptions};

const DEFAULT_WINDOW_WIDTH: f32 = 1280.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 820.0;
/// `electron/window-state.ts`.
pub(crate) const MIN_WINDOW_WIDTH: f32 = 400.0;
pub(crate) const MIN_WINDOW_HEIGHT: f32 = 620.0;
pub(crate) const FALLBACK_DISPLAY_WIDTH: f32 = 1440.0;
pub(crate) const FALLBACK_DISPLAY_HEIGHT: f32 = 900.0;
pub(crate) const WING_GLYPH_WIDTH: f32 = 17.0;
pub(crate) const WING_GLYPH_HEIGHT: f32 = 34.0;
const BADGE_PAD_X: f32 = 10.0;
const BADGE_PAD_Y: f32 = 4.0;
const CARD_BORDER_WIDTH: f32 = 1.0;

gpui::actions!(
    wings_app,
    [
        Quit,
        Hide,
        Minimize,
        Zoom,
        CloseWindow,
        OpenSettings,
        NewChat,
        NewTab,
        NewWindow,
        ReopenClosedTab,
        NextTab,
        PreviousTab,
        ToggleCommandPalette,
        ToggleSidebar,
        ToggleOverview,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleTheme,
        CycleSkin,
    ]
);
pub use wings_composer::edit_menu::{Copy, Cut, Paste, Redo, SelectAll, Undo};
/// Shuts down the active background [`crate::RuntimeGlobal`], if present, and
/// exits the GPUI application.
pub fn quit_app(cx: &mut App) {
    prepare_exit(cx);
    cx.quit();
}

/// Saves and stops everything a new process must not find running.
pub(crate) fn prepare_exit(cx: &mut App) {
    wings_platform::crash_record::mark_clean();
    quit_guard_glue::mark_confirmed(cx);
    crate::tab_actions::flush_all_before_exit(cx);
    crate::globals::evict_webview_host(cx);
    crate::globals::shut_down_runtime(cx);
    crate::prefs::flush_pending_saves();
    window_bounds::capture_and_flush_all(cx);
    perf_log::flush();
    #[cfg(any(unix, windows))]
    if cx.has_global::<crate::InstanceGuard>() {
        drop(cx.remove_global::<crate::InstanceGuard>());
    }
}
fn bind_secondary<A: Action>(cx: &App, key: &str, action: A) -> Option<KeyBinding> {
    KeyBinding::load(
        &format!("secondary-{key}"),
        Box::new(action),
        None,
        false,
        None,
        cx,
    )
    .ok()
}
pub(crate) fn with_active_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    if let Some(handle) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| f(window, cx));
        });
    }
}
pub(crate) fn with_active_workspace(
    cx: &mut App,
    allow_palette: bool,
    f: impl FnOnce(&mut WingsWorkspace, &mut Window, &mut Context<WingsWorkspace>) + 'static,
) {
    let Some(handle) = cx
        .active_window()
        .and_then(|window| window.downcast::<WingsWorkspace>())
    else {
        return;
    };
    cx.defer(move |cx| {
        let _ = handle.update(cx, |ws, window, cx| {
            let blocked = crate::keymap_run::keyboard_taken(ws, window, cx)
                || (!allow_palette && ws.shell.command_palette_open);
            if !blocked && !crate::first_run::is_effectively_open(ws) {
                f(ws, window, cx);
            }
        });
    });
}
fn on_shortcut<A: Action>(id: &'static str, cx: &mut App) {
    cx.on_action(move |_: &A, cx| {
        with_active_workspace(cx, false, move |ws, window, cx| {
            crate::keymap_run::run_menu(ws, id, window, cx);
        });
    });
}
/// Registers native application-menu actions, platform keybindings
/// (`secondary-` resolves to `cmd-` on macOS and `ctrl-` elsewhere), and the
/// top-level menu bar (`Hermes Wings`, `File`, `Edit`, `View`, `Window`).
///
/// The keymap binds its keys before `set_app_menus` so macOS populates
/// menu-item key equivalents. Edit actions (`Undo`, `Redo`, `Cut`, `Copy`,
/// `Paste`, `Select All`) use `MenuItem::os_action` so AppKit routes standard
/// responder selectors to embedded webviews while leaving no swallowing global
/// listener ahead of native `ComposerInput` key handling.
pub fn install_app_menus(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| quit_guard_glue::request_quit(cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, |window, _| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, |window, _| window.zoom_window()));
    cx.on_action(|_: &CloseWindow, cx| with_active_window(cx, window_bounds::close_window));
    on_shortcut::<OpenSettings>("nav.settings", cx);
    on_shortcut::<NewChat>("session.new", cx);
    on_shortcut::<NewTab>("session.newTab", cx);
    // Works with no window open. Deferred because the key press still holds its window.
    cx.on_action(|_: &NewWindow, cx| {
        cx.defer(|cx| {
            if !crate::keymap_run::active_window_blocks(cx) {
                open_main_window(cx);
            }
        });
    });
    on_shortcut::<ReopenClosedTab>("view.reopenTab", cx);
    on_shortcut::<NextTab>("session.next", cx);
    on_shortcut::<PreviousTab>("session.prev", cx);
    cx.on_action(|_: &ToggleCommandPalette, cx| {
        with_active_workspace(cx, true, |ws, window, cx| {
            ws.workspace.transcript.approval_ui.menu = None;
            ws.toggle_command_palette(window, cx)
        });
    });
    on_shortcut::<ToggleSidebar>("view.toggleSidebar", cx);
    on_shortcut::<ToggleOverview>("view.toggleRightSidebar", cx);
    // Never stops propagation: focused inputs and the key-down path keep first claim.
    cx.on_action(|_: &Undo, cx| {
        cx.propagate();
        let seen = WingsWorkspace::undo_key_claims();
        with_active_workspace(cx, false, move |ws, w, cx| {
            ws.handle_undo_action(seen, w, cx)
        });
    });
    cx.on_action(|_: &ZoomIn, cx| window_zoom::zoom_in(cx));
    cx.on_action(|_: &ZoomOut, cx| window_zoom::zoom_out(cx));
    cx.on_action(|_: &ZoomReset, cx| window_zoom::zoom_reset(cx));
    cx.on_action(|_: &ToggleTheme, cx| {
        with_active_workspace(cx, false, |ws, _, cx| ws.toggle_theme(cx));
    });
    cx.on_action(|_: &CycleSkin, cx| {
        with_active_workspace(cx, false, |ws, _, cx| ws.cycle_skin(cx));
    });

    crate::menu_bar::install(cx);
    crate::keymap_glue::install(cx);
}
/// Shortcuts outside the user's keymap. `taken` reports chords the keymap uses, which win.
pub(crate) fn fixed_bindings(cx: &App, taken: impl Fn(&str) -> bool) -> Vec<KeyBinding> {
    let bindings: Vec<KeyBinding> = [
        bind_secondary(cx, "q", Quit),
        #[cfg(target_os = "macos")]
        bind_secondary(cx, "h", Hide),
        #[cfg(target_os = "macos")]
        bind_secondary(cx, "alt-h", crate::menu_bar::HideOthers),
        #[cfg(target_os = "macos")]
        bind_secondary(cx, "ctrl-f", crate::menu_bar::ToggleFullScreen),
        bind_secondary(cx, "m", Minimize),
        #[cfg(target_os = "macos")]
        bind_secondary(cx, "shift-w", CloseWindow),
        bind_secondary(cx, "=", ZoomIn),
        bind_secondary(cx, "+", ZoomIn),
        bind_secondary(cx, "-", ZoomOut),
        bind_secondary(cx, "0", ZoomReset),
        bind_secondary(cx, "z", Undo),
        bind_secondary(cx, "shift-z", Redo),
        bind_secondary(cx, "x", Cut),
        bind_secondary(cx, "c", Copy),
        bind_secondary(cx, "v", Paste),
        bind_secondary(cx, "a", SelectAll),
    ]
    .into_iter()
    .flatten()
    .collect();
    let is_macos = cfg!(target_os = "macos");
    let free = |b: &KeyBinding| {
        // Undo and Redo stay bound: text fields need them, and archive undo checks its own key.
        b.action().partial_eq(&Undo)
            || b.action().partial_eq(&Redo)
            || b.keystrokes().iter().all(|ks| {
                !crate::keymap::combo_from_keystroke(ks.inner(), is_macos)
                    .is_some_and(|c| taken(&c))
            })
    };
    bindings.into_iter().filter(free).collect()
}
/// Reserves global Wings shortcuts on an embedded [`NativeView`] so GPUI routes
/// them before the hosted webview consumes them (`reserve_action` keys on concrete
/// `TypeId`). Edit/find/`Escape`, `ToggleTheme` (`shift+x`), `CycleSkin`, and
/// non-macOS `CloseWindow` stay unreserved; `OpenInBrowser` is browser-pane only.
pub fn reserve_native_view_actions(view: &NativeView) {
    view.reserve_action::<OpenSettings>();
    view.reserve_action::<NewChat>();
    view.reserve_action::<NewTab>();
    view.reserve_action::<NewWindow>();
    view.reserve_action::<ToggleCommandPalette>();
    view.reserve_action::<ToggleSidebar>();
    view.reserve_action::<ToggleOverview>();
    view.reserve_action::<ZoomReset>();
    view.reserve_action::<ZoomIn>();
    view.reserve_action::<ZoomOut>();
    view.reserve_action::<Quit>();
    view.reserve_action::<Hide>();
    view.reserve_action::<Minimize>();
    view.reserve_action::<crate::keymap_glue::ForwardNativeKey>();
    #[cfg(target_os = "macos")]
    view.reserve_action::<crate::menu_bar::HideOthers>();
    #[cfg(target_os = "macos")]
    view.reserve_action::<crate::menu_bar::ToggleFullScreen>();
    #[cfg(target_os = "macos")]
    view.reserve_action::<CloseWindow>();
}
/// Returns the default credential store directory wired on production startup.
pub fn production_credential_store_dir() -> Option<PathBuf> {
    creds::default_config_dir()
}
/// Registers [`OsKeychainBackend`] and the runtime folder before a `CredentialStore` opens.
pub fn register_production_keychain() -> bool {
    if cfg!(test) || creds::os_keychain_denied() {
        return false;
    }
    let dir = production_credential_store_dir();
    let keychain = creds::EarlyKeychain::new(Arc::new(OsKeychainBackend), dir.as_deref());
    if creds::set_default_keychain(Arc::new(keychain)).is_ok() {
        let chats = dir.as_ref().map(|d| d.join("saved-chats"));
        let config_dir = dir.clone();
        creds::set_runtime_store_dir(dir);
        wings_protocol::core::set_saved_chats_dir(chats);
        if let Some(d) = config_dir
            && d.join(crate::upstream::connection_store::CONNECTIONS_FILE_NAME)
                .is_file()
        {
            std::thread::spawn(move || {
                let mut store = crate::upstream::connection_store::ConnectionStore::with_dir(d);
                let urls: Vec<String> = store.list().iter().map(|c| c.url.clone()).collect();
                if store.load_error().is_none() {
                    wings_protocol::core::reconcile_saved_gateways(urls);
                }
            });
        }
        crate::upstream::bridge_ops::settings::start();
        return true;
    }
    let line = "[keychain] default credential backend already registered";
    eprintln!("hermes-wings: {line}");
    if let Some(dir) = app_log::config_dir() {
        let _ = app_log::append_line_in(&dir, line);
    }
    false
}
fn is_regular_file(path: &Path) -> bool {
    crate::upstream::bridge_ops::themes::open_regular_readonly(path).is_ok()
}
fn resolve_default_fixture_path_from(exe_dir: Option<&Path>, local: PathBuf) -> Option<PathBuf> {
    let bundled = exe_dir
        .and_then(Path::parent)
        .map(|c| c.join("Resources").join("golden-state.json"));
    let sibling = exe_dir.map(|d| d.join("fixtures").join("golden-state.json"));
    [bundled, Some(local), sibling]
        .into_iter()
        .flatten()
        .find(|p| is_regular_file(p))
}
/// Resolves the bundled, local, or sibling `golden-state.json` fixture, checking
/// `<exe>/../Resources/golden-state.json`, `./fixtures/golden-state.json`, then
/// `<exe_dir>/fixtures/golden-state.json`.
pub fn resolve_default_fixture_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    resolve_default_fixture_path_from(exe_dir, PathBuf::from("fixtures").join("golden-state.json"))
}
/// Initializes the `hermes-wings` `desktop.log` startup entry when not running
/// under test isolation guards.
pub fn init_app_log() -> Option<PathBuf> {
    if creds::os_keychain_denied() {
        return None;
    }
    let dir = app_log::config_dir()?;
    app_log::record_startup_in(&dir).ok()
}
#[path = "bootstrap_agent_window.rs"]
pub(crate) mod agent_window;
#[path = "bootstrap_paths.rs"]
pub(crate) mod bootstrap_paths;
#[path = "perf_log.rs"]
pub mod perf_log;
#[path = "quit_guard_glue.rs"]
pub(crate) mod quit_guard_glue;
#[path = "start_marks.rs"]
pub mod start_marks;
#[path = "window_zoom.rs"]
pub mod window_zoom;
pub use bootstrap_paths::resolve_webapp_dir;
/// Returns default centered [`WindowOptions`] for the main Wings window.
pub fn window_options(cx: &App) -> WindowOptions {
    window_options_for_size(cx, None)
}
/// Returns centered [`WindowOptions`] honoring an optional `(width, height)` override.
pub fn window_options_for_size(cx: &App, size_override: Option<(u32, u32)>) -> WindowOptions {
    let area = cx
        .primary_display()
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| {
            Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(FALLBACK_DISPLAY_WIDTH), px(FALLBACK_DISPLAY_HEIGHT)),
            )
        });
    let frame = centered_bounds(area, size_override);
    let mac = cfg!(target_os = "macos");
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(frame)),
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::new_static(APP_DISPLAY_NAME)),
            appears_transparent: true,
            traffic_light_position: mac.then(|| point(px(MAC_LIGHT_X), px(MAC_LIGHT_Y))),
        }),
        focus: true,
        show: true,
        is_movable: true,
        app_owns_titlebar_drag: mac,
        inactive_frame_interval: None,
        window_background: crate::backdrop::window_background(&Theme::current(cx)),
        ..Default::default()
    }
}
fn centered_bounds(area: Bounds<Pixels>, size_override: Option<(u32, u32)>) -> Bounds<Pixels> {
    let (width, height) = match size_override {
        Some((w, h)) => (px(w as f32), px(h as f32)),
        None => (
            px(DEFAULT_WINDOW_WIDTH).min(area.size.width),
            px(DEFAULT_WINDOW_HEIGHT).min(area.size.height),
        ),
    };
    Bounds::new(
        area.origin
            + point(
                ((area.size.width - width) * 0.5).max(px(0.0)),
                ((area.size.height - height) * 0.5).max(px(0.0)),
            ),
        size(width, height),
    )
}
/// Minimal connection status displayed by [`BootstrapRoot`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionStub {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}
impl ConnectionStub {
    /// Returns the localized Portal status label for this state.
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => wings_i18n::generated::get("redesign.agentSettings.disconnected")
                .unwrap_or("Disconnected"),
            Self::Connecting => {
                wings_i18n::generated::get("common.connecting").unwrap_or("Connecting")
            }
            Self::Connected => {
                wings_i18n::generated::get("connectors.connected").unwrap_or("Connected")
            }
        }
    }
}
/// Lightweight placeholder GPUI root view retained for smoke tests.
pub struct BootstrapRoot {
    status: ConnectionStub,
    focus: FocusHandle,
}
impl BootstrapRoot {
    /// Constructs a new [`BootstrapRoot`] with initial status `status`.
    pub fn new(status: ConnectionStub, cx: &mut Context<Self>) -> Self {
        Self {
            status,
            focus: cx.focus_handle(),
        }
    }

    /// Returns the currently displayed connection status stub.
    pub const fn status(&self) -> ConnectionStub {
        self.status
    }

    /// Updates the displayed connection status stub.
    pub fn set_status(&mut self, status: ConnectionStub, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }
}

impl Focusable for BootstrapRoot {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for BootstrapRoot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx);
        let baseline = cx
            .try_global::<WingsAppGlobals>()
            .map_or(wings_protocol::BASELINE_REV, |g| g.protocol_baseline);
        let live_webviews = webview_count(cx);
        let status_color = match self.status {
            ConnectionStub::Disconnected => theme.status_idle(),
            ConnectionStub::Connecting => theme.status_working(),
            ConnectionStub::Connected => theme.status_success(),
        };
        let meta = format!("v{APP_VERSION} · {baseline} · webviews={live_webviews}");

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .font_family(wings_ui::faces::body())
            .bg(theme.canvas())
            .text_color(theme.text_primary())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(spacing::PORTAL_COMPOSER_GAP))
                    .px(px(spacing::DIALOG_BODY_PADDING))
                    .py(px(spacing::DIALOG_BODY_PADDING))
                    .rounded(px(radius::PORTAL_RADIUS_PANEL))
                    .bg(theme.card())
                    .border(px(CARD_BORDER_WIDTH))
                    .border_color(theme.border_hairline())
                    .child(icon_sized(
                        Icon::HermesWing,
                        WING_GLYPH_WIDTH,
                        WING_GLYPH_HEIGHT,
                        theme.text_primary(),
                    ))
                    .child(
                        div()
                            .text_size(px(font_size::PORTAL_TYPE_DISPLAY_SM_SIZE))
                            .font_weight(font_weight_from_u16(font_weight::PORTAL_WEIGHT_MEDIUM))
                            .text_color(theme.text_primary())
                            .child(APP_DISPLAY_NAME),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(spacing::PORTAL_BREADCRUMB_GAP))
                            .px(px(BADGE_PAD_X))
                            .py(px(BADGE_PAD_Y))
                            .rounded(px(radius::PORTAL_RADIUS_ROUND))
                            .bg(theme.badge_neutral_fill())
                            .child(dot(spacing::PORTAL_DEVICE_DOT, status_color))
                            .child(
                                div()
                                    .text_size(px(font_size::PORTAL_TYPE_META_SIZE))
                                    .text_color(theme.badge_neutral_ink())
                                    .child(self.status.label()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                            .text_color(theme.text_tertiary())
                            .child(meta),
                    ),
            )
    }
}

fn apply_initial_window_focus(ws: &WingsWorkspace, window: &mut Window, cx: &mut App) {
    let gateway_focus = ws.gateway_input.focus_handle(cx);
    if !ws.workspace.composer.focused
        && !ws.first_run.owns_focus(window, cx)
        && window.focused(cx).as_ref() != Some(&gateway_focus)
    {
        window.focus(&ws.focus, cx);
    }
}
enum NewWindowTarget {
    Default,
    Tabs(agent_window::Tabs),
    Search(crate::chat_search::SearchWindow, Option<String>),
    LiveSession {
        session_id: String,
        profile: String,
        gateway_url: Option<String>,
    },
    FixtureSession {
        session_id: String,
        snapshot: Box<LoadedWorkspace>,
        options: Box<RuntimeOptions>,
    },
}
fn active_client_phase(cx: &App) -> Option<Phase> {
    cx.try_global::<ProtocolClientGlobal>()
        .map(|g| g.0.home_phase())
}
fn attach_or_create_live_workspace(
    opts: RuntimeOptions,
    gateway_url: Option<String>,
    session: Option<(String, String)>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> WingsWorkspace {
    let Some(phase) = active_client_phase(cx).filter(|&p| p != Phase::Setup) else {
        return WingsWorkspace::new_for_options(opts, window, cx);
    };
    let mut ws = live_workspace(opts, gateway_url, phase, window, cx);
    if phase == Phase::Online
        && let Some((profile, sid)) = session
    {
        crate::live_client::helpers::open_window_live_session(&mut ws, &profile, &sid, window, cx);
    } else {
        ws.sync_from_client(window, cx);
        ws.sync_live_draft(cx);
    }
    ws
}
fn live_workspace(
    opts: RuntimeOptions,
    gateway_url: Option<String>,
    phase: Phase,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> WingsWorkspace {
    let mode = crate::live_client::LiveState::mode_from_phase(phase);
    let url = gateway_url.or_else(|| {
        cx.try_global::<ProtocolClientGlobal>()
            .and_then(|g| g.0.gateway_url().map(str::to_owned))
    });
    let mut ws = WingsWorkspace::from_loaded(LoadedWorkspace::empty(url), mode, opts, cx);
    ws.configure_connect_inputs(cx);
    ws.start_live_pump(window, cx);
    ws.ensure_bridge_pump(window, cx);
    ws
}
fn build_workspace_for_target(
    target: NewWindowTarget,
    opts: RuntimeOptions,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> WingsWorkspace {
    match target {
        NewWindowTarget::FixtureSession {
            session_id,
            mut snapshot,
            options,
        } => {
            snapshot.composer.focused = false;
            let mut ws =
                WingsWorkspace::from_loaded(*snapshot, ConnectionMode::Fixture, *options, cx);
            ws.shell.tabs.clear();
            let _ = ws.open_in_new_tab(session_id, window, cx);
            ws
        }
        NewWindowTarget::LiveSession {
            session_id,
            profile,
            gateway_url,
        } => attach_or_create_live_workspace(
            opts,
            gateway_url,
            Some((profile, session_id)),
            window,
            cx,
        ),
        NewWindowTarget::Search(request, url) => {
            let mut ws = live_workspace(opts, url, Phase::Online, window, cx);
            request.show(&mut ws, window, cx);
            ws
        }
        NewWindowTarget::Tabs(tabs) => agent_window::with_tabs(tabs, opts, window, cx),
        NewWindowTarget::Default => {
            let is_fixture = opts.fixture_mode || opts.fixture_path.is_some();
            if !is_fixture && active_client_phase(cx).is_some_and(|p| p != Phase::Setup) {
                let gw = opts.gateway_url.clone();
                attach_or_create_live_workspace(opts, gw, None, window, cx)
            } else {
                WingsWorkspace::new_for_options(opts, window, cx)
            }
        }
    }
}
fn open_main_window_with(target: NewWindowTarget, cx: &mut App) {
    if quit_guard_glue::is_confirmed(cx) {
        return;
    }
    let runtime_options = match &target {
        NewWindowTarget::FixtureSession { options, .. } => (**options).clone(),
        _ => cx
            .try_global::<WingsAppGlobals>()
            .map(|g| g.options.clone())
            .unwrap_or_default(),
    };
    let effective_size = runtime_options.window_size.or_else(|| {
        runtime_options
            .state_preset
            .as_deref()
            .and_then(preset_viewport)
    });
    let (mut options, saved) =
        window_bounds::options_for_main(cx, &runtime_options, effective_size);
    if let NewWindowTarget::Tabs(tabs) = &target {
        tabs.place(&mut options, cx);
    }
    cx.open_window(options, move |window, cx| {
        start_marks::mark("system window");
        cx.new(move |cx| {
            let mut ws = build_workspace_for_target(target, runtime_options, window, cx);
            window_zoom::apply_startup(&ws.options, window, cx);
            window_bounds::attach(&mut ws, saved, window, cx);
            crate::theme_glue::attach(&mut ws, window, cx);
            crate::workspace_keys_extra::attach_tab_bar_pref(&mut ws, cx);
            crate::nav_history::attach(&ws, cx);
            crate::backdrop::attach(&mut ws, window, cx);
            apply_initial_window_focus(&ws, window, cx);
            perf_log::record_startup();
            start_marks::mark("content");
            ws
        })
    })
    .detach_and_log_err(cx);
}
/// Opens a new in-process [`WingsWorkspace`] window focused on `sid`.
pub(crate) fn open_session_from_workspace(
    ws: &mut WingsWorkspace,
    sid: String,
    profile: String,
    cx: &mut Context<WingsWorkspace>,
) -> bool {
    ws.dismiss_sidebar_menus();
    // No id opens a new chat of `profile`.
    let clean = crate::live_project_rows::subagent_delegate_sync::sanitize_session_id(&sid);
    let Some(clean) = clean.or(sid.is_empty().then_some("")) else {
        cx.notify();
        return false;
    };
    let sid = clean.to_owned();
    if ws.is_live_mode() {
        if !ws.is_live_online(cx) {
            ws.push_toast("Connect to a Hermes server first", None, ToastTone::Neutral);
            cx.notify();
            return false;
        }
        ws.flush_live_draft(cx);
        ws.live.multi_window_pinned = true;
        let gateway_url = ws.gateway_url.clone();
        let target = match crate::chat_search::SearchWindow::capture(ws, &sid, cx) {
            Some(request) => NewWindowTarget::Search(request, gateway_url),
            None => NewWindowTarget::LiveSession {
                session_id: sid,
                profile,
                gateway_url,
            },
        };
        open_main_window_with(target, cx);
        return true;
    }
    let mut options = ws.options.clone();
    (options.fixture_mode, options.state_preset) = (true, None);
    let snapshot = Box::new(ws.workspace.clone());
    open_main_window_with(
        NewWindowTarget::FixtureSession {
            session_id: sid,
            snapshot,
            options: Box::new(options),
        },
        cx,
    );
    true
}
/// Opens a new main window hosting the full five-crate [`WingsWorkspace`].
pub fn open_main_window(cx: &mut App) {
    crate::tray_glue::start(cx);
    start_marks::mark("tray");
    crate::quick_entry::start(cx);
    start_marks::mark("shortcut");
    crate::startup_log::record(cx);
    start_marks::mark("log");
    open_main_window_with(NewWindowTarget::Default, cx);
}

/// Opens a new window hosting [`BootstrapRoot`].
pub fn open_bootstrap_window(cx: &mut App) {
    let initial_status = if cx
        .try_global::<WingsAppGlobals>()
        .is_some_and(|g| g.options.gateway_url.is_some())
    {
        ConnectionStub::Connecting
    } else {
        ConnectionStub::Disconnected
    };
    let options = window_options(cx);
    cx.open_window(options, move |_, cx| {
        cx.new(move |cx| BootstrapRoot::new(initial_status, cx))
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod inline_tests {
    use super::*;
    use crate::globals::register_globals;
    #[test]
    fn production_credential_store_dir_matches_default() {
        crate::install_test_guards();
        let dir = production_credential_store_dir();
        assert!(dir == creds::default_config_dir() && dir == app_log::config_dir());
    }
    #[test]
    fn connection_stub_uses_localized_labels() {
        crate::install_test_guards();
        assert_eq!(ConnectionStub::Disconnected.label(), "Disconnected");
        assert_eq!(ConnectionStub::Connecting.label(), "Connecting");
        assert_eq!(ConnectionStub::Connected.label(), "Connected");
    }
    #[gpui::test]
    fn bootstrap_root_renders_with_zero_webviews(cx: &mut gpui::TestAppContext) {
        crate::install_test_guards();
        cx.update(|cx| {
            register_globals(cx, RuntimeOptions::default(), None);
            assert!(!register_production_keychain() && init_app_log().is_none());
        });
        let window = cx.add_window(|_, cx| BootstrapRoot::new(ConnectionStub::Disconnected, cx));
        window
            .update(cx, |root, _window, cx| {
                assert_eq!(root.status(), ConnectionStub::Disconnected);
                root.set_status(ConnectionStub::Connected, cx);
                assert_eq!(root.status(), ConnectionStub::Connected);
                assert_eq!(webview_count(cx), 0);
            })
            .expect("update bootstrap window");
    }
}
#[cfg(test)]
#[path = "bootstrap_tests.rs"]
mod tests;
