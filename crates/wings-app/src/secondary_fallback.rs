//! Native fallback card rendered when a secondary Portal webview is unmounted.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use crate::globals::{ProtocolClientGlobal, WebViewHostGlobal, WingsAppGlobals};
use crate::live_client::{LiveState, redact_display_url};
use crate::secondary::{SecondarySurfaceHost, route_for_destination};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{APP_VERSION, connect_card::sanitize_error_message};
use gpui::{
    App, AppContext, BorrowAppContext, Bounds, Context, Div, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, Rgba, SharedString, StatefulInteractiveElement, Styled, Window,
    canvas, div,
};
use serde_json::json;
use wings_icons::generated::Icon;
use wings_shell::model::{NavDestination, ShellAction, ShellActionHandler};
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::controls::{BadgeStyle, BadgeTone, ButtonSize, ButtonVariant, badge, button};
use wings_ui::icon::icon;
use wings_ui::scale::{design, px};
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_ui::{PortalAccent, Theme, ThemeMode};
use wings_webview::bridge::{
    PortalAccent as BridgeAccent, PortalBridgeFromWeb, ResolvedThemeMode,
    ThemeMode as BridgeThemeMode, ThemeState,
};
use wings_webview::embed::PortalEmbedConfig;
use wings_webview::guards::{backend_available, real_web_view_denied};
use wings_webview::{HostLifecycleState, WebViewError};

#[path = "secondary_skin.rs"]
mod secondary_skin;
pub(crate) use secondary_skin::{canonical_skin, emitted_skin, resolve_theme_with_skin};

fn back_btn(
    id: &'static str,
    primary: bool,
    t: &Theme,
    cb: &ShellActionHandler,
) -> impl IntoElement {
    let (cb, chats) = (Rc::clone(cb), NavDestination::Chats);
    let (var, sz) = (
        [ButtonVariant::Secondary, ButtonVariant::Primary][usize::from(primary)],
        [ButtonSize::Sm, ButtonSize::Md][usize::from(primary)],
    );
    button(id, "Back to Chats", var, sz, t)
        .on_click(move |_, w, cx| cb(ShellAction::SelectNav(chats), w, cx))
}

pub(crate) const NAV_RETRY_PREFIX: &str = "nav:retry:";

/// Maps a fallback card's `Retry` click, preserving non-default routes via `nav:retry:`.
pub(crate) fn retry_action(dest: NavDestination, route: &str) -> ShellAction {
    let norm = normalize_route_override(Some(route), "");
    let def = route_for_destination(dest).map(|(_, p)| p);
    if !norm.is_empty() && norm != "/" && def.is_some_and(|d| d != norm) {
        ShellAction::RunCommand(format!("{NAV_RETRY_PREFIX}{norm}"))
    } else {
        ShellAction::SelectNav(dest)
    }
}

fn retry_btn(
    dest: NavDestination,
    route: &str,
    primary: bool,
    t: &Theme,
    cb: &ShellActionHandler,
) -> impl IntoElement {
    use ButtonVariant::{Primary, Secondary};
    let (cb, action) = (Rc::clone(cb), retry_action(dest, route));
    let var = if primary { Primary } else { Secondary };
    button("secondary-retry-route", "Retry", var, ButtonSize::Md, t)
        .on_click(move |_, w, cx| cb(action.clone(), w, cx))
}

/// Official Microsoft Edge WebView2 Runtime download page opened on Windows when missing.
pub(crate) const WEBVIEW2_DOWNLOAD_URL: &str =
    "https://developer.microsoft.com/microsoft-edge/webview2/";
pub(crate) const WEBVIEW2_MISSING_COPY: &str = "Install the Microsoft Edge WebView2 Runtime to open this page in Hermes Wings, then click Retry.";
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InitFailure {
    pub(crate) reason: String,
    pub(crate) runtime_missing: bool,
}
pub(crate) fn classify_open_error(err: &WebViewError) -> (String, bool) {
    (err.to_string(), matches!(err, WebViewError::RuntimeMissing))
}
pub(crate) fn record_init_failure(
    slot: &Rc<RefCell<Option<InitFailure>>>,
    raw: &str,
    runtime_missing: bool,
) {
    let t = raw.trim();
    let reason = if !t.is_empty() {
        t.to_owned()
    } else if runtime_missing {
        WebViewError::RuntimeMissing.to_string()
    } else {
        "WebView initialization failed.".to_owned()
    };
    *slot.borrow_mut() = Some(InitFailure {
        reason,
        runtime_missing,
    });
}
pub(crate) fn validate_https_download_url(url: &str) -> Result<&str, String> {
    if url.chars().any(char::is_control) {
        return Err("download URL contains control characters".to_owned());
    }
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .filter(|r| !r.is_empty() && !r.starts_with('/'))
        .ok_or_else(|| "download URL must use https://".to_owned())?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') || trimmed.chars().any(char::is_whitespace) {
        return Err("download URL must contain a valid https host".to_owned());
    }
    Ok(trimmed)
}
pub(crate) fn open_webview2_download_url(url: &str) -> Result<(), String> {
    wings_platform::open_url_safely(validate_https_download_url(url)?)
}
fn download_webview2_btn(t: &Theme) -> impl IntoElement {
    let (v, s) = (ButtonVariant::Primary, ButtonSize::Md);
    button("secondary-download-webview2", "Download WebView2", v, s, t).on_click(|_, _, _| {
        drop(crate::open_failed::launch(|| {
            open_webview2_download_url(WEBVIEW2_DOWNLOAD_URL)
        }));
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FallbackCardState {
    pub(crate) runtime_missing: bool,
    pub(crate) show_download_webview2: bool,
    pub(crate) primary_action: &'static str,
    pub(crate) body: &'static str,
}
pub(crate) const fn fallback_card_state(
    has_error: bool,
    is_stub: bool,
    runtime_missing_flag: bool,
    is_windows: bool,
) -> FallbackCardState {
    let rm = runtime_missing_flag || (is_windows && is_stub);
    let (primary_action, body) = if rm {
        ("download_webview2", WEBVIEW2_MISSING_COPY)
    } else if is_stub {
        ("retry", "In-app webview is unavailable on this platform.")
    } else if has_error {
        ("retry", "Secondary Portal surface ready on demand.")
    } else {
        ("back", "Secondary Portal surface ready on demand.")
    };
    FallbackCardState {
        runtime_missing: rm,
        show_download_webview2: rm,
        primary_action,
        body,
    }
}

fn connect_card_btn(t: &Theme, cb: &ShellActionHandler) -> impl IntoElement {
    let (cb, id) = (Rc::clone(cb), "secondary-open-connect-card");
    let (v, s) = (ButtonVariant::Secondary, ButtonSize::Md);
    button(id, "Open Connect Card", v, s, t)
        .on_click(move |_, w, cx| cb(ShellAction::NewTab, w, cx))
}

fn should_show_connect_card(cx: &App) -> bool {
    let fixture = cx
        .try_global::<WingsAppGlobals>()
        .is_some_and(|g| g.options.fixture_mode);
    let online = cx
        .try_global::<ProtocolClientGlobal>()
        .is_some_and(|g| LiveState::mode_from_phase(g.0.phase) == ConnectionMode::Connected);
    !fixture && !online
}

struct SecondaryTooltip {
    text: SharedString,
    theme: Theme,
}

impl Render for SecondaryTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(spacing::PORTAL_SPACE_TIGHT))
            .py(px(4.0))
            .rounded(px(radius::PORTAL_RADIUS_SURFACE))
            .bg(self.theme.floating())
            .border_1()
            .border_color(self.theme.border_floating())
            .shadow(self.theme.shadow_floating())
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
            .text_color(self.theme.text_primary())
            .whitespace_nowrap()
            .child(self.text.clone())
    }
}

fn meta_row(
    id: &'static str,
    label: &'static str,
    val: impl Into<SharedString>,
    muted: bool,
    t: &Theme,
) -> Div {
    let (text, tip_theme) = (wings_ui::one_line(val), *t);
    let tip_text = text.clone();
    let color = [t.text_primary(), t.text_secondary()][usize::from(muted)];
    let cell = div()
        .id(id)
        .min_w_0()
        .flex_1()
        .truncate()
        .text_color(color)
        .timed_tooltip(TipKind::Default, move |_, cx| {
            let text = tip_text.clone();
            cx.new(|_| SecondaryTooltip {
                text,
                theme: tip_theme,
            })
            .into()
        })
        .child(text);
    div()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(fs::PORTAL_TYPE_META_SIZE))
        .text_color(t.text_tertiary())
        .child(div().flex_none().child(label))
        .child(cell)
}

pub(crate) fn fallback_status_pill(
    has_error: bool,
    is_stub: bool,
    count: usize,
) -> (&'static str, BadgeTone) {
    if has_error {
        ("Unavailable", BadgeTone::Danger)
    } else if is_stub {
        ("Unavailable", BadgeTone::Warning)
    } else if count > 0 {
        ("Ready", BadgeTone::Success)
    } else {
        ("No web view loaded", BadgeTone::Neutral)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct EmbedScope<'a> {
    pub(crate) profile: &'a str,
    pub(crate) connection_id: &'a str,
    pub(crate) session_id: Option<&'a str>,
}

impl<'a> EmbedScope<'a> {
    pub(crate) const fn new(
        profile: &'a str,
        connection_id: &'a str,
        session_id: Option<&'a str>,
    ) -> Self {
        Self {
            profile,
            connection_id,
            session_id,
        }
    }
}

/// Normalizes an optional explicit route override (trimming whitespace and
/// leading `#`, ensuring a leading `/`), returning `fallback` when blank,
/// containing control characters, or starting with `//` or `\`.
pub(crate) fn normalize_route_override(raw: Option<&str>, fallback: &str) -> String {
    match raw
        .map(|s| s.trim().trim_start_matches('#').trim())
        .filter(|s| {
            !s.is_empty()
                && !s.chars().any(char::is_control)
                && !s.starts_with("//")
                && !s.starts_with('\\')
                && !s.starts_with("/\\")
        }) {
        None => fallback.to_owned(),
        Some(s) if s.starts_with('/') => s.to_owned(),
        Some(s) => format!("/{s}"),
    }
}

/// Extracts a normalized route string from `guest.ready` or `guest.routeChanged`.
pub(crate) fn guest_route_from_message(msg: &PortalBridgeFromWeb) -> Option<String> {
    match msg {
        PortalBridgeFromWeb::Ready { route, .. } => {
            let norm = normalize_route_override(Some(route), "");
            (!norm.is_empty()).then_some(norm)
        }
        PortalBridgeFromWeb::RouteChanged { path, search, .. } => {
            let base = normalize_route_override(Some(path), "");
            if base.is_empty() || search.chars().any(char::is_control) {
                return None;
            }
            let q = search.trim();
            if q.is_empty() || q == "?" {
                Some(base)
            } else if q.starts_with('?') {
                Some(format!("{base}{q}"))
            } else {
                Some(format!("{base}?{q}"))
            }
        }
        _ => None,
    }
}

fn valid_bounds(bounds: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let (x, y) = (design(bounds.origin.x), design(bounds.origin.y));
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        .then_some(bounds)
}

/// Records `bounds` only when origin and size are finite and both dimensions are strictly positive.
pub(crate) fn record_non_empty_bounds(cell: &Cell<Option<Bounds<Pixels>>>, bounds: Bounds<Pixels>) {
    if let Some(valid) = valid_bounds(bounds) {
        cell.set(Some(valid));
    }
}

/// Updates `cell` for `last_bounds()` and returns the sanitized per-frame bounds (`None` if empty/invalid).
pub(crate) fn measure_bounds(
    cell: &Cell<Option<Bounds<Pixels>>>,
    bounds: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    record_non_empty_bounds(cell, bounds);
    valid_bounds(bounds)
}

#[path = "secondary_loopback.rs"]
mod loopback;
pub(crate) use loopback::{ensure_loopback, sync_loopback};

fn bounds_probe_with(
    cell: &Rc<Cell<Option<Bounds<Pixels>>>>,
    mut on_measure: impl FnMut(Option<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let cell = Rc::clone(cell);
    canvas(
        move |b, w, cx| {
            let current = measure_bounds(&cell, b);
            on_measure(current, w, cx);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Full-bleed invisible layout probe recording non-empty viewport bounds.
pub(crate) fn bounds_probe(cell: &Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    bounds_probe_with(cell, |_, _, _| {})
}

fn secondary_cover(bounds: Option<Bounds<Pixels>>) -> crate::menu_gate::WebCover {
    crate::menu_gate::WebCover {
        bounds,
        exclude: 0,
        include_toasts: true,
    }
}

/// Workspace-only wrapper used by unit tests; production callers use `_cx` or `_in`.
#[cfg(test)]
pub(crate) fn workspace_blocks_secondary(ws: &WingsWorkspace) -> bool {
    ws.shell.active_nav.is_native()
        || crate::menu_gate::any_workspace_web_cover(ws, secondary_cover(None))
}

/// Returns `true` when a workspace modal, shell overlay, `device_consent`, toast, or
/// native route would be occluded by a child-window webview (airspace guard on Windows/Linux).
/// macOS `gpui::NativeView` renders beneath Metal and does not call this path.
pub(crate) fn workspace_blocks_secondary_cx(ws: &WingsWorkspace, cx: &App) -> bool {
    ws.shell.active_nav.is_native()
        || crate::menu_gate::any_workspace_web_cover_cx(ws, cx, secondary_cover(None))
}

/// Full airspace guard including window-scoped pickers, `device_consent`, and sidebar geometry.
pub(crate) fn workspace_blocks_secondary_in(
    ws: &WingsWorkspace,
    window: &Window,
    cx: &App,
    bounds: Option<Bounds<Pixels>>,
) -> bool {
    ws.shell.active_nav.is_native()
        || crate::menu_gate::any_web_cover(ws, window, cx, secondary_cover(bounds))
}

pub(crate) fn sync_hosted_backend(
    host_id: u64,
    bounds: Option<Bounds<Pixels>>,
    scale: f32,
    blocked: bool,
    cx: &mut App,
) {
    if !cx.has_global::<WebViewHostGlobal>() {
        return;
    }
    let sanitized = (scale.is_finite() && scale > 0.0)
        .then(|| bounds.and_then(valid_bounds))
        .flatten();
    cx.update_global::<WebViewHostGlobal, _>(|global, _| {
        let Some(slot) = global.slot_by_host_mut(host_id) else {
            return;
        };
        let active = matches!(
            slot.host.state(),
            HostLifecycleState::Warming | HostLifecycleState::Active
        );
        if let Some(backend) = slot.host.backend_mut() {
            backend.sync_bounds(sanitized, scale);
            backend.set_visible(active && !blocked && sanitized.is_some());
            backend.pump_events();
        }
    });
}

/// Layout probe for child-window backends (`native_view == None`): records bounds
/// and forwards viewport geometry, scale factor, and overlay visibility.
pub(crate) fn hosted_bounds_probe(
    cell: &Rc<Cell<Option<Bounds<Pixels>>>>,
    host_id: u64,
) -> impl IntoElement {
    bounds_probe_with(cell, move |measured, window, cx| {
        let blocked = window
            .root::<WingsWorkspace>()
            .flatten()
            .is_some_and(|root| workspace_blocks_secondary_in(root.read(cx), window, cx, measured));
        sync_hosted_backend(host_id, measured, window.scale_factor(), blocked, cx);
    })
}

pub(crate) fn build_embed_config(
    root: &Path,
    theme: Theme,
    skin: &str,
    scope: EmbedScope<'_>,
    gw_url: &str,
    route: &str,
) -> PortalEmbedConfig {
    build_embed_config_at(root, theme, skin, scope, gw_url, route, None)
}

pub(crate) fn build_embed_config_at(
    root: &Path,
    theme: Theme,
    skin: &str,
    scope: EmbedScope<'_>,
    gw_url: &str,
    route: &str,
    prefs_path: Option<&Path>,
) -> PortalEmbedConfig {
    let resolved = resolve_theme_with_skin(theme, skin);
    let active_skin = emitted_skin(resolved, skin);
    let mut cfg = PortalEmbedConfig::new(root.to_path_buf());
    cfg.theme = bridge_theme(resolved, active_skin);
    cfg.accent = cfg.theme.accent;
    cfg.plugin_decisions = crate::plugin_decisions::handle_bridge("pluginDecisions.read", &[]);
    cfg.profile = scope.profile.to_owned();
    cfg.connection_id = if scope.connection_id.trim().is_empty() {
        "local".to_owned()
    } else {
        scope.connection_id.to_owned()
    };
    cfg.session_id = scope.session_id.map(str::to_owned);
    cfg.gateway_display_url = redact_display_url(gw_url);
    cfg.initial_route = route.to_owned();
    cfg.app_version = APP_VERSION.to_owned();
    cfg.find_text = secondary_skin::find_text();
    let mode_str = crate::theme_glue::mode_pref(&resolved);
    let flag = |on| if on { "true" } else { "false" };
    let autopredict = prefs_path.map_or_else(
        crate::prefs::load_composer_autopredict,
        crate::prefs::load_composer_autopredict_from,
    );
    let hide_timeline = prefs_path.map_or_else(
        crate::prefs::load_hide_thread_timeline,
        crate::prefs::load_hide_thread_timeline_from,
    );
    let always_ext = prefs_path.map_or_else(
        crate::prefs::load_always_external_links,
        crate::prefs::load_always_external_links_from,
    );
    cfg.ui_preferences_snapshot = json!({
        "exists": true,
        "revision": 1,
        "values": {
            "hermes.desktop.agentShell.v1": "true",
            "hermes-desktop-mode-v1": mode_str,
            "hermes-desktop-theme-v2": active_skin,
            "hermes.desktop.portalAccent.v1": cfg.theme.accent,
            "hermes.desktop.composerAutopredict.v1": flag(autopredict),
            "hermes.desktop.hideThreadTimeline": flag(hide_timeline),
            "hermes.desktop.alwaysExternalLinks.v1": flag(always_ext),
            "hermes.desktop.guidance.v1": "{\"firstTimeSplash\":\"seen\",\"renameSplash\":\"not_applicable\"}",
        }
    });
    crate::prefs::prefs_aux::prefs_shared::seed_snapshot_shared_and_status(
        &mut cfg.ui_preferences_snapshot,
        prefs_path,
    );
    cfg
}

pub(crate) fn bridge_theme(theme: Theme, skin: &str) -> ThemeState {
    let resolved = resolve_theme_with_skin(theme, skin);
    let mode = match crate::theme_glue::mode_pref(&resolved) {
        "system" => BridgeThemeMode::System,
        "dark" => BridgeThemeMode::Dark,
        _ => BridgeThemeMode::Light,
    };
    let resolved_mode = match resolved.mode {
        ThemeMode::Dark => ResolvedThemeMode::Dark,
        ThemeMode::Light => ResolvedThemeMode::Light,
    };
    let accent = match resolved.accent {
        PortalAccent::Blue => BridgeAccent::Blue,
        PortalAccent::Violet => BridgeAccent::Violet,
        PortalAccent::Pink => BridgeAccent::Pink,
        PortalAccent::Red => BridgeAccent::Red,
        PortalAccent::Orange => BridgeAccent::Orange,
        PortalAccent::Yellow => BridgeAccent::Yellow,
        PortalAccent::Green => BridgeAccent::Green,
        PortalAccent::Cyan => BridgeAccent::Cyan,
        PortalAccent::Custom(rgb) => BridgeAccent::Custom(rgb),
    };
    ThemeState {
        mode,
        resolved_mode,
        skin: emitted_skin(resolved, skin).to_owned(),
        accent,
        chrome_bg: format_rgba_hex(resolved.canvas().to_rgb()),
        page_bg: format_rgba_hex(resolved.stage().to_rgb()),
    }
}

fn channel_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

pub(crate) fn stage_rgba_u8(theme: Theme) -> (u8, u8, u8, u8) {
    let c = theme.stage().to_rgb();
    (
        channel_u8(c.r),
        channel_u8(c.g),
        channel_u8(c.b),
        channel_u8(c.a),
    )
}

pub(crate) fn format_rgba_hex(c: Rgba) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        channel_u8(c.r),
        channel_u8(c.g),
        channel_u8(c.b)
    )
}

pub(crate) fn sanitize_fallback_text(raw: &str, secrets: &[&str]) -> String {
    let s = sanitize_error_message(raw, secrets);
    s.chars().filter(|c| !c.is_control()).collect()
}

impl SecondarySurfaceHost {
    pub(crate) fn active_secret(&self) -> String {
        let u = self.upstream();
        u.active_connection().map_or_else(String::new, |c| c.token)
    }
    pub(crate) fn effective_note(&self) -> Option<String> {
        self.last_note.clone().or_else(|| {
            self.async_init_error
                .borrow()
                .as_ref()
                .map(|e| e.reason.clone())
        })
    }
    /// Returns `true` when the last webview init failed because the runtime is missing.
    pub fn is_runtime_missing(&self) -> bool {
        self.runtime_missing
            || self
                .async_init_error
                .borrow()
                .as_ref()
                .is_some_and(|e| e.runtime_missing)
    }
    pub(crate) fn has_async_init_error(&self) -> bool {
        self.async_init_error.borrow().is_some()
    }
    pub(crate) fn render_fallback_card(
        &self,
        dest: NavDestination,
        route: &str,
        count: usize,
        t: &Theme,
        cb: &ShellActionHandler,
        cx: &App,
    ) -> Div {
        let secret = self.active_secret();
        let secrets = [secret.as_str()];
        let note = |n| sanitize_fallback_text(n, &secrets);
        let raw_note = self.effective_note();
        let error_note = raw_note.as_deref().map(&note).filter(|n| !n.is_empty());
        let (has_error, is_stub) = (
            error_note.is_some(),
            !backend_available() && !real_web_view_denied(),
        );
        let state = fallback_card_state(
            has_error,
            is_stub,
            self.is_runtime_missing(),
            cfg!(target_os = "windows"),
        );
        let (unavailable, show_connect) = (
            has_error || is_stub || state.runtime_missing,
            should_show_connect_card(cx),
        );
        let (hdr_icon, hdr_ink) = if has_error {
            (Icon::Warning, t.badge_error_ink())
        } else {
            (
                [Icon::ExternalLink, Icon::Warning][usize::from(is_stub || state.runtime_missing)],
                t.text_secondary(),
            )
        };
        let (pill_label, pill_tone) =
            fallback_status_pill(has_error, is_stub || state.runtime_missing, count);
        let title = div()
            .min_w_0()
            .truncate()
            .font_family(wings_ui::faces::display())
            .text_size(px(fs::PORTAL_TYPE_DISPLAY_SM_SIZE))
            .font_weight(Theme::weight_display())
            .text_color(t.text_primary())
            .child(dest.label());
        let pill = badge(pill_label, pill_tone, BadgeStyle::Pill, t);
        let left = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(icon(hdr_icon, 16.0, hdr_ink))
            .child(title)
            .child(pill);
        let top_btn = back_btn("secondary-back-to-chats-header", false, t, cb);
        let hdr = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .pb(px(12.0))
            .border_b_1()
            .border_color(t.border_divider())
            .child(left)
            .child(top_btn);

        let mut card = div()
            .debug_selector(|| "portal-secondary-fallback".to_owned())
            .w_full()
            .max_w(px(468.0))
            .p(px(spacing::DIALOG_BODY_PADDING))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .rounded(px(radius::PORTAL_RADIUS_PANEL))
            .bg(t.elevated())
            .border_1()
            .border_color(t.border_hairline())
            .shadow(t.shadow_floating())
            .child(hdr);

        if let Some(msg) = error_note {
            card = card.child(
                div()
                    .debug_selector(|| "portal-secondary-error".to_owned())
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(9.0))
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                    .bg(t.badge_error_fill())
                    .border_1()
                    .border_color(t.border_danger())
                    .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                    .line_height(px(lh::CONVERSATION_CAPTION_LINE_HEIGHT))
                    .text_color(t.badge_error_ink())
                    .child(div().flex_none().pt(px(1.0)).child(icon(
                        Icon::Warning,
                        14.0,
                        t.badge_error_ink(),
                    )))
                    .child(div().min_w_0().flex_1().child(SharedString::from(msg))),
            );
        }
        if state.runtime_missing || !has_error {
            card = card.child(
                div()
                    .text_size(px(fs::PORTAL_TYPE_COMPACT_SIZE))
                    .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
                    .text_color(t.text_secondary())
                    .child(state.body),
            );
        }
        let rid = "secondary-fallback-route";
        card = card.child(meta_row(rid, "Route:", note(route), false, t));
        if let Some(url) = &self.loopback_url {
            let (lid, lb) = ("secondary-fallback-loopback", redact_display_url(url));
            card = card.child(meta_row(lid, "Loopback:", lb, true, t));
        }
        let mut foot = div()
            .pt(px(4.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));
        let retry = retry_btn(
            dest,
            route,
            unavailable && !state.show_download_webview2,
            t,
            cb,
        );
        let back = back_btn("secondary-back-to-chats-card", !unavailable, t, cb);
        foot = if state.show_download_webview2 {
            foot.child(download_webview2_btn(t))
                .child(retry)
                .child(back)
        } else {
            foot.child(back).child(retry)
        };
        if show_connect {
            foot = foot.child(connect_card_btn(t, cb));
        }
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .font_family(wings_ui::faces::body())
            .font_weight(Theme::weight_regular())
            .p(px(24.0))
            .child(bounds_probe(&self.last_bounds))
            .child(card.child(foot))
    }
}

#[cfg(test)]
#[path = "secondary_fallback_tests.rs"]
mod tests;
