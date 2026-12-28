//! Native GPUI renderer for the first-run connection chooser, remote setup form,
//! and one-time install card (`desktop-install-overlay.tsx`, `remote-setup/*`).

#[path = "first_run_light_welcome.rs"]
mod light_welcome;
#[path = "first_run_view_remote.rs"]
pub(super) mod remote_view;

use super::{
    FirstRunScreen, copy_install_command, install_command_for, open_remote, platform_label,
    retry_local_detect, view_install_docs,
};
use crate::workspace::WingsWorkspace;
use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Context, Deferred, Div, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Stateful, StatefulInteractiveElement,
    Styled, Window, div, point, prelude::FluentBuilder,
};
use wings_i18n::format_install_unsupported_desc;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_platform::hermes_home::PlatformKind;
use wings_tokens::generated::{colors, radius};
use wings_ui::controls::ButtonVariant;
use wings_ui::icon::{icon, spinner};
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::{design, px};
use wings_ui::theme::{FONT_MONO, Theme, css_shadow_blur};
use wings_ui::z_order::{self, deferred_layer};

pub(super) type WsCx<'a> = Context<'a, WingsWorkspace>;
pub(super) type WsAction = fn(&mut WingsWorkspace, &mut Window, &mut WsCx<'_>);

pub(super) struct BtnSpec {
    pub(super) id: &'static str,
    pub(super) label: SharedString,
    pub(super) leading: Option<AnyElement>,
    pub(super) variant: ButtonVariant,
    pub(super) disabled: bool,
    pub(super) focused: bool,
    pub(super) on_click: Option<WsAction>,
}

fn shadow_nous(theme: &Theme) -> Vec<BoxShadow> {
    let base = theme.color(colors::PORTAL_RAW_SHADOW_8);
    let layer = |y, blur, spread, alpha| BoxShadow {
        color: base.opacity(alpha),
        offset: point(px(0.0), px(y)),
        blur_radius: css_shadow_blur(blur),
        spread_radius: px(spread),
        inset: false,
    };
    vec![
        layer(2.0, 4.0, -2.0, 0.07),
        layer(8.0, 12.0, -6.0, 0.06),
        layer(20.0, 28.0, -14.0, 0.06),
    ]
}

fn stroke_nous(theme: &Theme) -> Hsla {
    theme
        .text_primary()
        .opacity(if theme.is_dark() { 0.08 } else { 0.06 })
}

pub(super) fn header_row(title: &'static str, desc: &'static str, theme: &Theme) -> Div {
    let mark = if theme.is_dark() {
        Icon::NousGirlDark
    } else {
        Icon::NousGirlLight
    };
    let h = div()
        .text_size(px(20.0))
        .line_height(px(28.0))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_primary())
        .child(title);
    let p = div()
        .mt(px(6.0))
        .text_size(px(14.0))
        .line_height(px(20.0))
        .text_color(theme.text_muted())
        .child(desc);
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(16.0))
        .child(icon(mark, 44.0, theme.text_primary()))
        .child(div().flex().flex_col().min_w_0().flex_1().child(h).child(p))
}

pub(super) fn panel_shell(max_width: f32, selector: &'static str, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .w_full()
        .max_w(px(max_width))
        .rounded(px(12.0))
        .border_1()
        .border_color(stroke_nous(theme))
        .bg(theme.color(colors::COLOR_CARD))
        .p(px(32.0))
        .shadow(shadow_nous(theme))
        .flex()
        .flex_col()
}

pub(super) fn render_btn(spec: BtnSpec, theme: &Theme, cx: &WsCx<'_>) -> Stateful<Div> {
    let (bg, hover_bg, active_bg, fg, border) = match spec.variant {
        ButtonVariant::Primary => (
            theme.primary(),
            theme.primary().opacity(0.9),
            theme.primary().opacity(0.8),
            theme.text_on_primary(),
            None,
        ),
        ButtonVariant::Ghost => (
            theme.transparent(),
            theme.control_hover(),
            theme.control_pressed(),
            theme.text_primary(),
            None,
        ),
        _ => (
            theme.control(),
            theme.control_hover(),
            theme.control_pressed(),
            theme.text_primary(),
            Some(theme.border_control()),
        ),
    };
    let rim = if spec.focused {
        Some(theme.focus_ring())
    } else {
        border
    };
    let id = spec.id;
    let mut el = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .min_h(px(32.0))
        .px(px(if rim.is_some() { 11.0 } else { 12.0 }))
        .py(px(if rim.is_some() { 5.0 } else { 6.0 }))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL.max(6.0)))
        .bg(bg)
        .text_color(fg)
        .text_size(px(13.0))
        .line_height(px(18.0))
        .font_weight(Theme::weight_medium())
        .whitespace_nowrap()
        .when_some(rim, |d, c| d.border_1().border_color(c))
        .when_some(spec.leading, |d, ic| d.child(ic))
        .child(spec.label);
    if spec.disabled {
        return el.opacity(theme.opacity_disabled()).cursor_default();
    }
    el = el
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg));
    if let Some(handler) = spec.on_click {
        let weak = cx.entity().downgrade();
        el = el.on_click(move |_, win, cx| {
            let _ = weak.update(cx, |ws, cx| handler(ws, win, cx));
        });
    }
    el
}

/// [`render_btn`] with a Tab stop and the shared focus ring.
pub(super) fn focus_btn(spec: BtnSpec, theme: &Theme, cx: &WsCx<'_>) -> AnyElement {
    let (id, label) = (spec.id, spec.label.clone());
    let Some(handler) = spec.on_click.filter(|_| !spec.disabled) else {
        return render_btn(spec, theme, cx).into_any_element();
    };
    let weak = cx.entity().downgrade();
    let press = move |_: &ClickEvent, win: &mut Window, cx: &mut App| {
        let _ = weak.update(cx, |ws, cx| handler(ws, win, cx));
    };
    let face = render_btn(spec, theme, cx);
    RevealBar::new(format!("{id}-bar"), id, div().flex().flex_none(), theme)
        .always_shown()
        .button(RevealButton::host(id, label, face, press))
        .into_any_element()
}

fn install_to_row(root: &str, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .gap(px(4.0))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(theme.text_muted())
        .when(!root.is_empty(), |d| {
            d.child(strings::INSTALL_INSTALL_TO).child(
                div()
                    .font_family(FONT_MONO)
                    .text_color(theme.color(colors::UI_TEXT_SECONDARY))
                    .child(root.to_owned()),
            )
        })
}

pub(super) fn alert_line(
    selector: &'static str,
    msg: impl Into<SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .text_size(px(14.0))
        .line_height(px(20.0))
        .text_color(theme.text_danger())
        .child(
            div()
                .pt(px(2.0))
                .child(icon(Icon::Error, 16.0, theme.text_danger())),
        )
        .child(div().min_w_0().flex_1().child(msg.into()))
}

fn on_copy(ws: &mut WingsWorkspace, _win: &mut Window, cx: &mut WsCx<'_>) {
    copy_install_command(ws, cx);
}

fn on_docs(ws: &mut WingsWorkspace, _win: &mut Window, cx: &mut WsCx<'_>) {
    view_install_docs(ws, cx);
}

fn render_one_time_install(ws: &WingsWorkspace, theme: &Theme, cx: &WsCx<'_>) -> Div {
    let st = &ws.first_run;
    let platform = PlatformKind::current();
    let desc = format_install_unsupported_desc(platform_label(platform));
    let cmd = install_command_for(platform);
    let copy_lbl = if st.copied_command {
        strings::INSTALL_COPIED_OUTPUT
    } else {
        strings::INSTALL_COPY_COMMAND
    };
    let cmd_block = div()
        .mt(px(16.0))
        .flex()
        .flex_col()
        .child(
            div()
                .mb(px(6.0))
                .text_size(px(12.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_muted())
                .child(strings::INSTALL_INSTALL_COMMAND),
        )
        .child(
            div()
                .debug_selector(|| "first-run-install-cmd".to_owned())
                .w_full()
                .rounded(px(6.0))
                .border_1()
                .border_color(stroke_nous(theme))
                .bg(theme.color(colors::UI_BG_QUINARY))
                .px(px(12.0))
                .py(px(10.0))
                .font_family(FONT_MONO)
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(theme.text_primary())
                .child(cmd),
        )
        .child(
            div()
                .mt(px(8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(render_btn(
                    BtnSpec {
                        id: "first-run-copy-cmd",
                        label: copy_lbl.into(),
                        leading: None,
                        variant: ButtonVariant::Secondary,
                        disabled: false,
                        focused: st.install_focus_idx == 0,
                        on_click: Some(on_copy),
                    },
                    theme,
                    cx,
                ))
                .child(render_btn(
                    BtnSpec {
                        id: "first-run-view-docs",
                        label: strings::INSTALL_VIEW_DOCS.into(),
                        leading: None,
                        variant: ButtonVariant::Ghost,
                        disabled: false,
                        focused: st.install_focus_idx == 1,
                        on_click: Some(on_docs),
                    },
                    theme,
                    cx,
                )),
        );
    let footer = div()
        .mt(px(24.0))
        .pt(px(8.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(install_to_row(st.local_state.active_root(), theme))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(render_btn(
                    BtnSpec {
                        id: "first-run-install-connect",
                        label: strings::INSTALL_CONNECT_EXISTING_SHORT.into(),
                        leading: Some(
                            icon(Icon::Globe, 14.0, theme.text_primary()).into_any_element(),
                        ),
                        variant: ButtonVariant::Secondary,
                        disabled: false,
                        focused: st.install_focus_idx == 2,
                        on_click: Some(open_remote),
                    },
                    theme,
                    cx,
                ))
                .child(render_btn(
                    BtnSpec {
                        id: "first-run-retry",
                        label: strings::INSTALL_RETRY_AFTER_RUN.into(),
                        leading: st
                            .local_detecting
                            .then(|| spinner(14.0, theme.text_on_primary()).into_any_element()),
                        variant: ButtonVariant::Primary,
                        disabled: st.local_detecting,
                        focused: st.install_focus_idx == 3,
                        on_click: Some(retry_local_detect),
                    },
                    theme,
                    cx,
                )),
        );
    panel_shell(576.0, "first-run-install-card", theme)
        .child(
            div()
                .text_size(px(20.0))
                .line_height(px(28.0))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_primary())
                .child(strings::INSTALL_ONE_TIME_TITLE),
        )
        .child(
            div()
                .mt(px(8.0))
                .text_size(px(14.0))
                .line_height(px(20.0))
                .text_color(theme.text_muted())
                .child(desc),
        )
        .child(cmd_block)
        .child(footer)
}

pub(super) fn render(
    ws: &WingsWorkspace,
    theme: &Theme,
    window: &Window,
    cx: &WsCx<'_>,
) -> Deferred {
    let viewport_w = design(window.viewport_size().width);
    let wide = viewport_w >= 640.0;
    let is_light_welcome = ws.first_run.screen == FirstRunScreen::Choice;
    let panel = match ws.first_run.screen {
        FirstRunScreen::Choice => light_welcome::render(ws, wide, viewport_w, theme, cx),
        FirstRunScreen::Remote => remote_view::render_remote(ws, theme, window, cx),
        FirstRunScreen::OneTimeInstall => render_one_time_install(ws, theme, cx),
    };
    let scroll = div()
        .id("first-run-scroll")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&ws.first_run.scroll_handle)
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .min_h_full()
                .w_full()
                .flex_shrink_0()
                .p(px(16.0))
                .child(panel),
        );
    let overlay = div()
        .occlude()
        .debug_selector(|| "first-run-overlay".to_owned())
        .absolute()
        .inset_0()
        .bg(theme.color(colors::COLOR_BACKGROUND))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .track_focus(&ws.first_run.focus)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(if is_light_welcome {
            light_welcome::backdrop_layers(theme)
                .child(div().absolute().inset_0().child(scroll))
                .into_any_element()
        } else {
            scroll.into_any_element()
        });
    deferred_layer(overlay, z_order::SETUP)
}
