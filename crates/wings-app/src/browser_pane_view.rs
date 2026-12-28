//! GPUI toolbar and content view for the docked in-app browser right pane.
//!
//! All copy comes strictly from [`wings_i18n::generated::strings`], all colors
//! from [`Theme`] tokens, and all glyphs from [`wings_icons::generated::Icon`].

use super::{
    BrowserPaneError, close_pane, copy_current_url, go_back, go_forward, open_current_external,
    open_link_default, reload, retry, sync_host_config,
};
use crate::live_bridge_helpers::{MAX_BRIDGE_PAYLOAD_BYTES, owned_host_op_target};
use crate::secondary_fallback::{measure_bounds, resolve_theme_with_skin, stage_rgba_u8};
use crate::workspace::WingsWorkspace;
use gpui::{
    App, AppContext, Bounds, Context, Div, Global, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, SharedString, Stateful, StatefulInteractiveElement, Styled, Window,
    canvas, div, prelude::FluentBuilder, relative,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_shell::model::ToastTone;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};
use wings_webview::BrowserHost;
use wings_webview::bridge::{
    BridgeError, PORTAL_BRIDGE_HANDLER, PortalBridgeFromWeb, PortalBridgeToWeb,
};
use wings_webview::embed::script::PORTAL_EMBED_BRIDGE_HANDLER;
use wings_webview::embed::{PortalLoopbackServer, validate_external_url};
use wings_webview::preview_host::{PreviewOpenError, PreviewWebViewHost};

#[path = "agent_preview.rs"]
pub(crate) mod agent_preview;
#[path = "browser_restart.rs"]
pub(super) mod restart;

const TOOLBAR_ICON_PX: f32 = 13.0;
const TOOLBAR_BUTTON_PX: f32 = spacing::PORTAL_TARGET_MIN;
const INLINE_ICON_PX: f32 = 12.0;
const INLINE_BUTTON_PX: f32 = 20.0;
const PROGRESS_BAR_HEIGHT_PX: f32 = 2.0;
const FALLBACK_ICON_PX: f32 = 24.0;
const FALLBACK_MAX_WIDTH_PX: f32 = 300.0;

pub(super) use super::menu::BrowserPaneTooltip;

pub(super) fn bar_button(
    id: &'static str,
    kind: Icon,
    label: impl Into<SharedString>,
    enabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let (tip_theme, tip_text) = (*theme, label.into());
    let base = if enabled {
        icon_button(id, kind, TOOLBAR_ICON_PX, TOOLBAR_BUTTON_PX, theme)
    } else {
        div()
            .id(id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(TOOLBAR_BUTTON_PX))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(theme.transparent())
            .opacity(theme.opacity_disabled())
            .child(icon(kind, TOOLBAR_ICON_PX, theme.text_secondary()))
    };
    base.debug_selector(move || id.to_owned())
        .timed_tooltip(TipKind::Default, move |_, cx| {
            cx.new(|_| BrowserPaneTooltip {
                text: tip_text.clone(),
                theme: tip_theme,
            })
            .into()
        })
}

fn progress_bar(progress: f64, theme: &Theme) -> Div {
    let frac = if progress.is_finite() {
        progress.clamp(0.05, 1.0) as f32
    } else {
        0.15
    };
    div()
        .debug_selector(|| "browser-pane-progress".to_owned())
        .flex_none()
        .w_full()
        .h(px(PROGRESS_BAR_HEIGHT_PX))
        .bg(theme.border_hairline())
        .child(div().h_full().w(relative(frac)).bg(theme.brand()))
}

pub(crate) const fn fallback_copy(error: BrowserPaneError) -> (Icon, &'static str, &'static str) {
    use BrowserPaneError as E;
    match error {
        E::Unavailable => (
            Icon::Error,
            strings::PREVIEW_UNAVAILABLE,
            strings::PREVIEW_WEB_EMBEDDED_PREVIEW_HINT,
        ),
        E::LoadFailed => (
            Icon::Error,
            strings::PREVIEW_WEB_FAILED_TO_LOAD,
            strings::PREVIEW_WEB_UNREACHABLE_DESCRIPTION,
        ),
        E::Blocked => (
            Icon::Error,
            strings::PREVIEW_WEB_FAILED_TO_LOAD,
            strings::PREVIEW_WEB_BLANK_PAGE_BODY,
        ),
        E::Blank => (
            Icon::Globe,
            strings::PREVIEW_WEB_FALLBACK_TITLE,
            strings::PREVIEW_WEB_BLANK_PAGE_BODY,
        ),
    }
}

fn render_fallback(
    error: BrowserPaneError,
    active_url: &str,
    restart: Option<&restart::Restart>,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let (glyph, title, description) = fallback_copy(error);
    let running = restart.is_some_and(|r| r.running);
    let said = restart.map(|r| r.message.as_str()).unwrap_or_default();
    let description = if said.is_empty() { description } else { said }.to_owned();
    let can_act = !active_url.is_empty()
        && !matches!(error, BrowserPaneError::Blocked | BrowserPaneError::Blank);
    let actions = can_act.then(|| {
        let (weak_open, weak_retry) = (cx.weak_entity(), cx.weak_entity());
        let open_btn = button(
            "browser-pane-fallback-open",
            strings::PREVIEW_OPEN_IN_BROWSER,
            ButtonVariant::Primary,
            ButtonSize::Sm,
            theme,
        )
        .debug_selector(|| "browser-pane-fallback-open".to_owned())
        .on_click(move |_, _, cx| _ = weak_open.update(cx, open_current_external));
        let retry_btn = button(
            "browser-pane-fallback-retry",
            strings::PREVIEW_WEB_TRY_AGAIN,
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            theme,
        )
        .debug_selector(|| "browser-pane-fallback-retry".to_owned())
        .on_click(move |_, window, cx| _ = weak_retry.update(cx, |ws, cx| retry(ws, window, cx)));
        let ask_btn = (error == BrowserPaneError::LoadFailed).then(|| {
            let label = if running {
                strings::PREVIEW_WEB_RESTARTING
            } else {
                strings::PREVIEW_WEB_ASK_RESTART
            };
            let id = "browser-pane-ask-restart";
            button(id, label, ButtonVariant::Secondary, ButtonSize::Sm, theme)
                .debug_selector(|| id.to_owned())
                .when(running, |el| el.opacity(0.6))
                .on_click(cx.listener(|ws, _, window, cx| restart::ask(ws, window, cx)))
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(spacing::PORTAL_SPACE_TIGHT))
            .pt(px(4.0))
            .child(open_btn)
            .child(retry_btn)
            .children(ask_btn)
    });
    let card = div()
        .debug_selector(|| "browser-pane-fallback".to_owned())
        .w_full()
        .max_w(px(FALLBACK_MAX_WIDTH_PX))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .text_center()
        .child(icon(glyph, FALLBACK_ICON_PX, theme.text_tertiary()))
        .child(
            div()
                .text_size(px(fs::PORTAL_TYPE_UI_SIZE))
                .line_height(px(lh::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(title),
        )
        .child(
            div()
                .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                .text_color(theme.text_secondary())
                .child(description),
        )
        .children(actions);
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(16.0))
        .child(card)
}

fn render_hosted_surface(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> Div {
    let bounds_cell = std::rc::Rc::clone(&ws.browser_pane.last_bounds);
    let weak = cx.weak_entity();
    let probe = canvas(
        move |bounds, window, cx| {
            let measured = measure_bounds(&bounds_cell, bounds);
            let scale = window.scale_factor();
            let _ = weak.update(cx, |this, cx| {
                let blocked = workspace_blocks_browser_pane_in(this, window, cx, measured);
                sync_hosted_bounds(this, measured, scale, blocked);
            });
        },
        |_, _, _, _| {},
    )
    .size_full();
    div()
        .debug_selector(|| "browser-pane-hosted-surface".to_owned())
        .flex_1()
        .min_w_0()
        .min_h_0()
        .size_full()
        .overflow_hidden()
        .child(probe)
}

fn render_toolbar(
    ws: &WingsWorkspace,
    active_url: &str,
    loading: bool,
    can_back: bool,
    can_forward: bool,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let weak_back = cx.weak_entity();
    let weak_fwd = cx.weak_entity();
    let weak_reload = cx.weak_entity();
    let weak_copy = cx.weak_entity();
    let weak_close = cx.weak_entity();
    let input = ws.browser_pane.url_input.clone();
    let input_for_focus = input.clone();
    let has_url = !active_url.is_empty();
    let tip_theme = *theme;

    let back_btn = bar_button(
        "browser-pane-back",
        Icon::ArrowLeft,
        strings::PREVIEW_WEB_GO_BACK,
        can_back,
        theme,
    )
    .when(can_back, |el| {
        el.on_click(move |_, _, cx| {
            let _ = weak_back.update(cx, go_back);
        })
    });
    let fwd_btn = bar_button(
        "browser-pane-forward",
        Icon::ArrowRight,
        strings::PREVIEW_WEB_GO_FORWARD,
        can_forward,
        theme,
    )
    .when(can_forward, |el| {
        el.on_click(move |_, _, cx| {
            let _ = weak_fwd.update(cx, go_forward);
        })
    });
    let reload_btn = bar_button(
        "browser-pane-reload",
        Icon::UpdatesSync,
        strings::PREVIEW_WEB_RELOAD,
        true,
        theme,
    )
    .on_click(move |_, _, cx| {
        let _ = weak_reload.update(cx, reload);
    });
    let more_btn = super::menu::render_more_button(ws, theme, cx);
    let close_btn = bar_button(
        "browser-pane-close",
        Icon::Close,
        strings::PREVIEW_CLOSE_PANE,
        true,
        theme,
    )
    .on_click(move |_, _, cx| {
        let _ = weak_close.update(cx, close_pane);
    });

    let leading = if loading {
        spinner(INLINE_ICON_PX, theme.text_tertiary()).into_any_element()
    } else {
        icon(Icon::Globe, INLINE_ICON_PX, theme.text_tertiary()).into_any_element()
    };
    let copy_btn = icon_button(
        "browser-pane-copy-url",
        Icon::Copy,
        INLINE_ICON_PX,
        INLINE_BUTTON_PX,
        theme,
    )
    .debug_selector(|| "browser-pane-copy-url".to_owned())
    .timed_tooltip(TipKind::Default, move |_, cx| {
        cx.new(|_| BrowserPaneTooltip {
            text: SharedString::new_static(strings::CONTEXT_MENU_LINK_COPY_URL),
            theme: tip_theme,
        })
        .into()
    })
    .on_mouse_down(MouseButton::Left, |_, _, cx: &mut App| {
        cx.stop_propagation();
    })
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        let _ = weak_copy.update(cx, copy_current_url);
    });

    let address_border = if ws.browser_pane.url_invalid {
        theme.border_danger()
    } else {
        theme.border_field()
    };
    let address_bar = div()
        .id("browser-pane-address-wrap")
        .debug_selector(|| "browser-pane-address-wrap".to_owned())
        .flex_1()
        .min_w_0()
        .h(px(TOOLBAR_BUTTON_PX))
        .mx(px(2.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(address_border)
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            let handle = gpui::Focusable::focus_handle(input_for_focus.read(cx), cx);
            window.focus(&handle, cx);
            cx.stop_propagation();
        })
        .child(leading)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(input.into_any_element()),
        )
        .when(has_url, |el| el.child(copy_btn));

    div()
        .debug_selector(|| "browser-pane-toolbar".to_owned())
        .flex_none()
        .w_full()
        .min_h(px(spacing::PORTAL_ROW_CHROME))
        .px(px(6.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(px(2.0))
        .bg(theme.chrome())
        .border_b_1()
        .border_color(theme.border_hairline())
        .child(back_btn)
        .child(fwd_btn)
        .child(reload_btn)
        .child(address_bar)
        .child(more_btn)
        .child(close_btn)
}

/// Renders the complete docked browser pane (toolbar, progress bar, and host surface).
pub(crate) fn render_browser_pane(
    ws: &WingsWorkspace,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let nav = ws.browser_pane.nav_state();
    let active_url = ws.browser_pane.active_url();
    let loading = nav.loading || ws.browser_pane.has_pending_open();
    let toolbar = render_toolbar(
        ws,
        &active_url,
        loading,
        nav.can_go_back,
        nav.can_go_forward,
        theme,
        cx,
    );
    let content = if let Some(err) = ws.browser_pane.error {
        let restart = ws.browser_pane.restart.as_ref();
        let restart = restart.filter(|r| r.url == active_url);
        render_fallback(err, &active_url, restart, theme, cx)
    } else if let Some(nv) = ws.browser_pane.native_view() {
        div()
            .debug_selector(|| "browser-pane-native-host".to_owned())
            .key_context(crate::keymap_glue::BROWSER_PANE_CONTEXT)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .child(nv.clone())
    } else if ws.browser_pane.is_host_open() {
        render_hosted_surface(ws, cx)
    } else {
        div()
            .debug_selector(|| "browser-pane-loading".to_owned())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(spacing::PORTAL_SPACE_TIGHT))
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .text_color(theme.text_secondary())
            .child(spinner(14.0, theme.text_tertiary()))
            .child(strings::PREVIEW_LOADING)
    };
    let root = div()
        .debug_selector(|| "portal-browser-pane".to_owned())
        .size_full()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .bg(theme.stage_fill())
        .text_color(theme.text_primary())
        .child(toolbar)
        .when(loading, |el| el.child(progress_bar(nav.progress, theme)))
        .child(content)
        .when(ws.browser_pane.extras.console.open, |el| {
            el.child(super::console::render_console(ws, theme, cx))
        });
    super::menu::attach_more_menu(ws, root, &active_url, theme, cx)
}

/// Returns `true` when `raw` starts with `http://` or `https://` (ASCII case-insensitive).
pub(crate) fn is_web_href(raw: &str) -> bool {
    let t = raw.trim();
    t.get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || t.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
}

/// Normalizes typed address-bar input without promoting disallowed schemes.
pub(super) fn normalize_address_input(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || t.contains("://") || t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return t.to_owned();
    }
    if let Some((head, tail)) = t.split_once(':') {
        let is_scheme = head.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
            && head
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        let port = tail.split(['/', '?', '#', '\\']).next().unwrap_or("");
        if is_scheme && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit())) {
            return t.to_owned();
        }
    }
    let auth = t.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth
        .strip_prefix('[')
        .and_then(|r| r.split(']').next().map(|h| format!("[{h}]")))
        .or_else(|| auth.split(':').next().map(str::to_owned))
        .unwrap_or_default();
    let h = host.trim_end_matches('.');
    let lo = h.eq_ignore_ascii_case("localhost") || matches!(h, "127.0.0.1" | "0.0.0.0" | "[::1]");
    format!("{}://{t}", if lo { "http" } else { "https" })
}

pub(super) fn is_connector_auth_link(url: &str) -> bool {
    let t = url.trim();
    t.get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .and_then(|_| t[8..].split_once('/'))
        .is_some_and(|(h, p)| {
            h.eq_ignore_ascii_case("connect.composio.dev") && p.starts_with("link/")
        })
}

/// Outcome of intercepting an inbound `guest.openExternal` bridge payload.
#[derive(Debug, PartialEq)]
pub(crate) enum GuestOpenLinkOutcome {
    /// Payload is not a trusted, in-bounds `guest.openExternal` message.
    NotOpenLink,
    /// `guest.openExternal` was accepted and handled (do not fall through).
    Handled(PortalBridgeFromWeb),
    /// `guest.openExternal` was rejected and dropped (do not fall through).
    Rejected,
}

fn forbidden_open_external(id: &str) -> PortalBridgeToWeb {
    PortalBridgeToWeb::BridgeResponse {
        id: id.to_owned(),
        ok: false,
        payload: None,
        error: Some(BridgeError {
            code: "forbidden".to_owned(),
            message: "external URL rejected".to_owned(),
            status: Some(403),
            body: None,
        }),
    }
}

/// Intercepts `guest.openExternal` using `serde_json` (decoding `\u` escapes
/// and whitespace) and enforces slot ownership and URL policy without ever
/// falling through to generic `handle_open_external` dispatch.
pub(crate) fn try_handle_guest_open_link(
    ws: &mut WingsWorkspace,
    handler: &str,
    payload: &str,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) -> GuestOpenLinkOutcome {
    let trusted = handler == PORTAL_BRIDGE_HANDLER || handler == PORTAL_EMBED_BRIDGE_HANDLER;
    if !trusted || payload.len() > MAX_BRIDGE_PAYLOAD_BYTES {
        return GuestOpenLinkOutcome::NotOpenLink;
    }
    let Ok(msg) = serde_json::from_str::<PortalBridgeFromWeb>(payload) else {
        return GuestOpenLinkOutcome::NotOpenLink;
    };
    let PortalBridgeFromWeb::OpenExternal { id, url } = &msg else {
        return GuestOpenLinkOutcome::NotOpenLink;
    };
    let Some((surface, Some(gen_id))) = owned_host_op_target(&ws.secondary, cx) else {
        // Preserve legacy blocked-scheme toast for unset-handle mounted callers
        // without falling through to dispatch or posting a bridge reply.
        let unset_mounted = ws.secondary.slot_handle.is_none()
            && ws.secondary.owns_slot(cx)
            && ws
                .secondary
                .with_host(cx, |h| h.current_handle().is_some())
                .unwrap_or(false);
        if unset_mounted && let Err(err) = validate_external_url(url) {
            let _ = ws.secondary.upstream().take_last_open_external_error();
            ws.push_open_external_failure(url, &err.to_string(), cx);
            cx.notify();
        }
        return GuestOpenLinkOutcome::Rejected;
    };
    if let Err(err) = validate_external_url(url) {
        let _ = ws.secondary.upstream().take_last_open_external_error();
        let _ =
            ws.secondary
                .deliver_bridge_response(surface, gen_id, forbidden_open_external(id), cx);
        ws.push_open_external_failure(url, &err.to_string(), cx);
        cx.notify();
        return GuestOpenLinkOutcome::Rejected;
    }
    sync_host_config(ws, cx);
    if ws.browser_pane.host.validate_url(url).is_err() {
        let _ = ws.secondary.upstream().take_last_open_external_error();
        let _ =
            ws.secondary
                .deliver_bridge_response(surface, gen_id, forbidden_open_external(id), cx);
        ws.push_toast(
            strings::PREVIEW_WEB_FAILED_TO_LOAD,
            None,
            ToastTone::Warning,
        );
        cx.notify();
        return GuestOpenLinkOutcome::Rejected;
    }
    let _ = ws.secondary.upstream().take_last_open_external_error();
    let ok = open_link_default(ws, url, Some(window), false, cx).succeeded();
    let reply = if ok {
        PortalBridgeToWeb::BridgeResponse {
            id: id.clone(),
            ok: true,
            payload: None,
            error: None,
        }
    } else {
        forbidden_open_external(id)
    };
    let _ = ws
        .secondary
        .deliver_bridge_response(surface, gen_id, reply, cx);
    GuestOpenLinkOutcome::Handled(msg)
}

pub(super) fn configure_native_view_if_needed(ws: &mut WingsWorkspace, cx: &mut App) {
    let resolved = resolve_theme_with_skin(ws.theme, &ws.skin);
    let bp = &mut ws.browser_pane;
    if !bp.native_view_configured
        && let Some(nv) = bp.host.native_view().cloned()
    {
        crate::keymap_glue::mount_browser_pane_native_view(&nv, resolved, cx);
        (bp.native_view_configured, bp.last_bg_theme) = (true, Some(resolved));
    } else if bp.last_bg_theme != Some(resolved) {
        let (r, g, b, a) = stage_rgba_u8(resolved);
        if let Some(nv) = bp.host.native_view().cloned() {
            nv.set_background(resolved.stage(), cx);
        } else if let Some(backend) = bp.host.backend_mut() {
            backend.set_background_rgba(r, g, b, a);
        }
        bp.last_bg_theme = Some(resolved);
    }
}

fn browser_cover(bounds: Option<Bounds<Pixels>>) -> crate::menu_gate::WebCover {
    crate::menu_gate::WebCover {
        bounds,
        exclude: 0,
        include_toasts: true,
    }
}

#[cfg(test)]
pub(crate) fn workspace_blocks_browser_pane(ws: &WingsWorkspace) -> bool {
    ws.browser_pane.tools.covers_browser()
        || !ws.shell.shows(wings_shell::narrow::Side::Right)
        || !ws.shell.active_nav.is_native()
        || crate::menu_gate::any_workspace_web_cover(ws, browser_cover(None))
}

pub(crate) fn workspace_blocks_browser_pane_in(
    ws: &WingsWorkspace,
    window: &Window,
    cx: &App,
    bounds: Option<Bounds<Pixels>>,
) -> bool {
    ws.browser_pane.tools.covers_browser()
        || !ws.shell.shows(wings_shell::narrow::Side::Right)
        || !ws.shell.active_nav.is_native()
        || crate::menu_gate::any_web_cover(ws, window, cx, browser_cover(bounds))
}

fn sync_hosted_bounds(
    ws: &mut WingsWorkspace,
    bounds: Option<Bounds<Pixels>>,
    scale: f32,
    blocked: bool,
) {
    let sanitized = (scale.is_finite() && scale > 0.0)
        .then_some(bounds)
        .flatten();
    let visible = ws.browser_pane.is_active()
        && ws.browser_pane.error.is_none()
        && !blocked
        && sanitized.is_some();
    if let Some(backend) = ws.browser_pane.host.backend_mut() {
        backend.sync_bounds(sanitized, scale);
        backend.set_visible(visible);
        backend.pump_events();
    }
}

/// Tooltip in the pane's style.
pub(crate) fn tooltip(text: impl Into<SharedString>, theme: Theme, cx: &mut App) -> gpui::AnyView {
    let text = text.into();
    cx.new(|_| BrowserPaneTooltip { text, theme }).into()
}

pub(super) struct BotOriginEntry {
    origin: String,
    guard: PreviewWebViewHost,
    lease: Weak<()>,
}
/// App-scoped registry of live and stopping `BotScreen` loopback server origins.
pub(super) type OriginRegistry = Rc<RefCell<Vec<BotOriginEntry>>>;
struct BotOriginRegistryGlobal(OriginRegistry);
impl Global for BotOriginRegistryGlobal {}
pub(super) fn origin_registry(cx: &mut App) -> OriginRegistry {
    if let Some(g) = cx.try_global::<BotOriginRegistryGlobal>() {
        return Rc::clone(&g.0);
    }
    let reg = Rc::new(RefCell::new(Vec::new()));
    cx.set_global(BotOriginRegistryGlobal(Rc::clone(&reg)));
    reg
}
pub(super) fn register_bot_origin(origin: &str, cx: &mut App) -> Arc<()> {
    let reg = origin_registry(cx);
    let lease = Arc::new(());
    let mut entries = reg.borrow_mut();
    entries.retain(|e| e.lease.strong_count() > 0);
    let guard = PreviewWebViewHost::new().with_embed_origin(Some(origin.to_owned()));
    entries.push(BotOriginEntry {
        origin: origin.to_owned(),
        guard,
        lease: Arc::downgrade(&lease),
    });
    lease
}
pub(super) fn matches_bot_origin(reg: &OriginRegistry, url: &str) -> bool {
    let mut entries = reg.borrow_mut();
    entries.retain(|e| e.lease.strong_count() > 0);
    entries.iter().any(|e| {
        matches!(
            e.guard.validate_url(url),
            Err(PreviewOpenError::EmbedOriginBlocked)
        )
    })
}
pub(super) fn first_live_bot_origin(reg: &OriginRegistry) -> Option<String> {
    let mut entries = reg.borrow_mut();
    entries.retain(|e| e.lease.strong_count() > 0);
    entries.first().map(|e| e.origin.clone())
}
pub(super) fn guard_browser_host(mut host: BrowserHost, reg: OriginRegistry) -> BrowserHost {
    let (reg_nav, prev_block) = (Rc::clone(&reg), host.block_navigation);
    host.block_navigation = Some(Rc::new(move |url| {
        prev_block.as_ref().is_some_and(|pred| pred(url)) || matches_bot_origin(&reg_nav, url)
    }));
    let prev_open = host.open_external;
    host.open_external = Rc::new(move |url| {
        if !matches_bot_origin(&reg, url) {
            prev_open(url);
        }
    });
    host
}
// `_server` drops strictly before `_lease` so the origin lease stays live until stop completes.
struct ServerLease {
    _server: PortalLoopbackServer,
    _lease: Option<Arc<()>>,
}
pub(super) fn take_embed_server(
    host: &mut wings_webview::WebViewHost,
    lease: &mut Option<(String, Arc<()>)>,
) -> (Option<PortalLoopbackServer>, Option<Arc<()>>) {
    let taken = lease.take().map(|(_, l)| l);
    let running = host
        .embed_server()
        .is_some_and(PortalLoopbackServer::is_running);
    let empty = wings_webview::embed::PortalEmbedConfig::new(std::path::PathBuf::new());
    let srv = running
        .then(|| PortalLoopbackServer::from_config(&empty))
        .and_then(|idle| host.attach_embed_server(idle));
    (srv, taken)
}
pub(super) fn same_origin_url(prev: &str, origin: &str) -> bool {
    let base = origin.trim_end_matches('/');
    prev.strip_prefix(base)
        .is_some_and(|r| r.is_empty() || r.starts_with(['/', '?', '#']))
}
pub(super) fn drop_embed_with_lease(server: Option<PortalLoopbackServer>, lease: Option<Arc<()>>) {
    let Some(_server) = server else { return };
    let owned = ServerLease {
        _server,
        _lease: lease,
    };
    let _ = std::thread::Builder::new()
        .name("wings-embed-stop".into())
        .spawn(move || drop(owned));
}
