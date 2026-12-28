//! Deferred GPUI overlay surface hosting the single active inline embed or
//! `::preview` widget slot when open (zero elements allocated at rest).

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Bounds, Context, Div, InteractiveElement, MouseButton, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size as fs, line_height_px as lh, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::{icon, spinner};
use wings_ui::z_order::{MODAL_BACKDROP, MODAL_CONTENT, deferred_layer};
use wings_webview::inline_preview_shell::{
    INLINE_PREVIEW_DEFAULT_HEIGHT, INLINE_PREVIEW_MAX_FRAME_WIDTH, clamp_frame_height,
};

use super::{
    ActiveKind, blocks_inline_preview_cx, blocks_inline_preview_in, drain_inline_preview_events,
};
use crate::secondary_fallback::{measure_bounds, resolve_theme_with_skin};
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane;

const HEADER_ICON_PX: f32 = 14.0;
const HEADER_BUTTON_PX: f32 = spacing::PORTAL_TARGET_MIN;
const SHEET_PADDING_PX: f32 = 24.0;

fn render_hosted_surface(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> Div {
    let bounds_cell = Rc::clone(&ws.inline_preview.last_bounds);
    let weak = cx.weak_entity();
    let probe = canvas(
        move |bounds, window, cx| {
            let measured = measure_bounds(&bounds_cell, bounds);
            let scale = window.scale_factor();
            let _ = weak.update(cx, |this, cx| {
                sync_hosted_bounds(this, window, cx, measured, scale);
                drain_inline_preview_events(this, cx);
            });
        },
        |_, _, _, _| {},
    )
    .size_full();
    div()
        .debug_selector(|| "inline-preview-hosted-surface".to_owned())
        .size_full()
        .overflow_hidden()
        .child(probe)
}

/// The page in the slot, if one is mounted.
pub(crate) fn hosted_page(ws: &WingsWorkspace, cx: &Context<WingsWorkspace>) -> Option<Div> {
    if let Some(nv) = ws.inline_preview.host.native_view() {
        let page = div()
            .debug_selector(|| "inline-preview-native-host".to_owned())
            .size_full()
            .overflow_hidden()
            .child(nv.clone());
        return Some(page);
    }
    let mounted = ws.inline_preview.host.is_mounted();
    mounted.then(|| render_hosted_surface(ws, cx))
}

fn sync_hosted_bounds(
    ws: &mut WingsWorkspace,
    window: &gpui::Window,
    cx: &gpui::App,
    bounds: Option<Bounds<Pixels>>,
    scale: f32,
) {
    let sanitized = (scale.is_finite() && scale > 0.0)
        .then_some(bounds)
        .flatten();
    let visible = ws.inline_preview.host.is_mounted()
        && !blocks_inline_preview_in(ws, window, cx, sanitized)
        && sanitized.is_some();
    ws.inline_preview.host.sync_bounds(sanitized, scale);
    ws.inline_preview.host.set_visible(visible);
}

fn header_bar(
    glyph: Icon,
    title: String,
    source_url: Option<String>,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let weak_close = cx.weak_entity();
    let open_btn = source_url.map(|url| {
        let weak_open = cx.weak_entity();
        icon_button(
            "inline-preview-open-external",
            Icon::ExternalLink,
            HEADER_ICON_PX,
            HEADER_BUTTON_PX,
            theme,
        )
        .debug_selector(|| "inline-preview-open-external".to_owned())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_open.update(cx, |ws, cx| browser_pane::open_external(ws, &url, cx));
        })
    });
    let close_btn = icon_button(
        "inline-preview-close",
        Icon::Close,
        HEADER_ICON_PX,
        HEADER_BUTTON_PX,
        theme,
    )
    .debug_selector(|| "inline-preview-close".to_owned())
    .on_click(move |_, _, cx| {
        cx.stop_propagation();
        let _ = weak_close.update(cx, WingsWorkspace::close_inline_preview);
    });
    div()
        .flex_none()
        .w_full()
        .min_h(px(spacing::PORTAL_ROW_CHROME))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .gap(px(spacing::PORTAL_SPACE_TIGHT))
        .bg(theme.chrome())
        .border_b_1()
        .border_color(theme.border_hairline())
        .child(icon(glyph, HEADER_ICON_PX, theme.text_secondary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(fs::PORTAL_TYPE_META_SIZE))
                .line_height(px(lh::PORTAL_BREADCRUMB_LINE))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_primary())
                .child(SharedString::from(title)),
        )
        .children(open_btn)
        .child(close_btn)
}

/// Mounts the deferred inline preview backdrop and card onto `root` when active or loading.
pub(super) fn attach(
    ws: &WingsWorkspace,
    root: Div,
    theme: &Theme,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let blocked = if ws.inline_preview.host.native_view().is_some() {
        !ws.shell.active_nav.is_native()
            || crate::menu_gate::any_native_sheet_cover(
                ws,
                cx,
                crate::menu_gate::INLINE_PREVIEW_SELF,
            )
    } else {
        blocks_inline_preview_cx(ws, cx)
    };
    if !ws.inline_preview.is_open() || blocked {
        return root;
    }
    let resolved = resolve_theme_with_skin(*theme, &ws.skin);
    let (glyph, title, source_url, width_px, height_px) =
        if let Some(active) = ws.inline_preview.active.as_ref() {
            let glyph = match active.kind {
                ActiveKind::Artifact(_) => return root,
                ActiveKind::Embed(_) => Icon::Globe,
                ActiveKind::Widget { .. } => Icon::FileText,
            };
            (
                glyph,
                active.title.clone(),
                active.source_url.clone(),
                active.width_px,
                active.height_px,
            )
        } else if let Some(pending) = ws.inline_preview.pending.as_ref() {
            let h = pending
                .initial_height
                .map(clamp_frame_height)
                .unwrap_or(INLINE_PREVIEW_DEFAULT_HEIGHT) as f32;
            (
                Icon::FileText,
                pending.file.clone(),
                None,
                INLINE_PREVIEW_MAX_FRAME_WIDTH as f32,
                h,
            )
        } else {
            return root;
        };
    let body = hosted_page(ws, cx).unwrap_or_else(|| {
        div()
            .debug_selector(|| "inline-preview-loading".to_owned())
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(spacing::PORTAL_SPACE_TIGHT))
            .text_size(px(fs::PORTAL_TYPE_META_SIZE))
            .text_color(resolved.text_secondary())
            .child(spinner(14.0, resolved.text_tertiary()))
            .child(strings::PREVIEW_LOADING)
    });
    let card = div()
        .id("portal-inline-preview-card")
        .debug_selector(|| "portal-inline-preview-card".to_owned())
        .w(px(width_px))
        .max_w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_SURFACE))
        .bg(resolved.stage())
        .border_1()
        .border_color(resolved.border_floating())
        .shadow(resolved.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_color(resolved.text_primary())
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header_bar(glyph, title, source_url, &resolved, cx))
        .child(
            div()
                .w_full()
                .h(px(height_px))
                .min_h(px(120.0))
                .overflow_hidden()
                .when(ws.inline_preview.active.is_some(), |el| {
                    el.bg(resolved.stage())
                })
                .child(body),
        );
    let card_corners = if ws.inline_preview.host.native_view().is_some() {
        wings_ui::backdrop::corners::CornerSet::BOTTOM
    } else {
        wings_ui::backdrop::corners::CornerSet::NONE
    };
    let card_spandrel = wings_ui::backdrop::over(resolved.stage(), resolved.scrim());
    let card = wings_ui::backdrop::corners::wrap_rounded_frame_corners(
        card,
        px(radius::PORTAL_RADIUS_SURFACE),
        Pixels::from(1.0),
        card_corners,
        move |_, _, _, _| card_spandrel,
    );
    let weak_bg = cx.weak_entity();
    let backdrop = div()
        .id("portal-inline-preview-backdrop")
        .debug_selector(|| "portal-inline-preview-backdrop".to_owned())
        .absolute()
        .inset_0()
        .bg(resolved.scrim())
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_bg.update(cx, WingsWorkspace::close_inline_preview);
        });
    let sheet = div()
        .absolute()
        .inset_0()
        .p(px(SHEET_PADDING_PX))
        .flex()
        .items_center()
        .justify_center()
        .child(card);
    root.child(deferred_layer(backdrop, MODAL_BACKDROP))
        .child(deferred_layer(sheet, MODAL_CONTENT))
}
