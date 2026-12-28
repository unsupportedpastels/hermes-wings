//! Compact inline connection-status notice and disabled-control helpers for the composer.
//!
//! Mirrors Hermes Desktop `584faaea58acf` (`app/chat/composer/connection-notice.tsx` and
//! `app/chat/composer/index.tsx:238-241`): sits above the composer without covering the
//! transcript while the chat's own machine is unreachable, its resume failed, or a
//! reachable chat is taking more than 2 s to re-attach.

use gpui::{
    Div, InteractiveElement, MouseButton, ParentElement, Stateful, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerMenu, on_click_action};
use crate::names::Named;
use crate::view::COMPOSER_MAX_WIDTH_PX;

/// Inline status pill displayed above the composer while the chat cannot send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionNotice {
    /// Localized status copy (e.g. `"Homelab is unreachable"` or reconnect failure).
    pub message: String,
    /// Whether the pill displays a clickable Retry button emitting
    /// [`ComposerAction::RetryConnection`].
    pub can_retry: bool,
    /// Calm re-attach in progress on a reachable machine (Desktop
    /// `connection-notice.tsx:22-45`): muted tone, spinner icon, no paused suffix.
    pub reconnecting: bool,
}

/// Formats the displayed pill line matching Desktop `connection-notice.tsx:43-44`.
pub fn format_connection_notice_text(notice: &ConnectionNotice) -> String {
    if !notice.reconnecting && notice.message != strings::DESKTOP_CHAT_UPDATES_PAUSED {
        format!(
            "{} \u{b7} {}",
            notice.message,
            strings::DESKTOP_CHAT_UPDATES_PAUSED
        )
    } else {
        notice.message.clone()
    }
}

/// Renders the compact `composer-connection-notice` pill.
pub(crate) fn render_connection_notice(
    notice: &ConnectionNotice,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let tone = if notice.reconnecting {
        theme.text_muted()
    } else {
        theme.status_danger()
    };
    let border = theme.border_control().opacity(0.65);
    let msg = format_connection_notice_text(notice);
    let glyph = if notice.reconnecting {
        spinner(14.0, tone)
    } else {
        icon(Icon::Error, 14.0, tone)
    };
    div()
        .flex()
        .min_w_0()
        .max_w_full()
        .items_center()
        .gap(px(8.0))
        .rounded(px(radius::RADIUS_LG))
        .border_1()
        .border_color(border)
        .bg(theme.composer_fill())
        .px(px(10.0))
        .py(px(4.0))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .text_color(tone)
        .debug_selector(|| "composer-connection-notice".to_owned())
        .child(div().flex_none().flex().items_center().child(glyph))
        .child(div().min_w_0().flex_1().child(msg))
        .when(notice.can_retry, |el| {
            el.child(
                button(
                    "composer-connection-retry",
                    strings::DESKTOP_RESUME_RETRY,
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    theme,
                )
                .flex_none()
                .h(px(24.0))
                .min_h(px(24.0))
                .px(px(8.0))
                .on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_click(on_click_action(handler, ComposerAction::RetryConnection)),
            )
        })
}

/// Prepends the compact above-composer notice strip when `notice` is `Some`, leaving
/// `root` untouched otherwise.
pub(crate) fn wrap_with_connection_notice(
    root: Div,
    notice: Option<&ConnectionNotice>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let Some(notice) = notice else {
        return root;
    };
    let strip = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .px(px(5.0))
        .pb(px(6.0))
        .debug_selector(|| "composer-above".to_owned())
        .child(render_connection_notice(notice, theme, handler));
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .max_w(px(COMPOSER_MAX_WIDTH_PX))
        .child(strip)
        .child(root)
}

/// Styles a composer toolbar pill (`model` / `effort`), dimming and suppressing hover/active
/// interaction while `disabled` is true.
pub(crate) fn style_pill_base(
    id: &'static str,
    open: bool,
    disabled: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let hover_bg = theme.token_color("portal-raw-ink-4", colors::PORTAL_RAW_INK_4);
    let open_bg = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);
    let active_bg = theme.control_pressed();
    let bg = if open && !disabled {
        open_bg
    } else {
        theme.transparent()
    };
    let d = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(crate::toolbar::PILL_HEIGHT_PX))
        .pl(px(10.0))
        .pr(px(6.0))
        .bg(bg)
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .on_mouse_down(MouseButton::Left, stop_mouse_down);
    if disabled {
        d.cursor_default().opacity(theme.opacity_disabled())
    } else {
        d.cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
    }
}

/// Renders the dimmed, non-interactive Send button shown when the composer has payload
/// while sending is disabled.
pub(crate) fn render_disabled_send_button(base: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
    base.bg(theme.brand())
        .opacity(theme.opacity_disabled())
        .cursor_default()
        .named_hoverable(strings::COMPOSER_SEND, false, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(icon(Icon::Send, 16.0, theme.text_on_brand()))
}

/// Renders the dimmed, non-interactive Talk CTA shown when the composer is empty while
/// sending is disabled.
pub(crate) fn render_disabled_talk_button(
    base: Stateful<Div>,
    icon_size_px: f32,
    theme: &Theme,
) -> Stateful<Div> {
    base.bg(theme.composer_cta_fill())
        .opacity(theme.opacity_disabled())
        .cursor_default()
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .child(icon(
            Icon::AudioWaveform,
            icon_size_px,
            theme.composer_cta_ink(),
        ))
}

/// Renders the leading attach (`+`) control toggling the Attach menu, dimming and dropping
/// hover/click when disabled.
pub(crate) fn render_attach_button(
    disabled: bool,
    size_px: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    if disabled {
        return div()
            .id("composer-attach")
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(px(size_px))
            .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
            .bg(theme.transparent())
            .opacity(theme.opacity_disabled())
            .cursor_default()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .child(icon(Icon::Plus, 20.0, theme.text_secondary()));
    }
    icon_button("composer-attach", Icon::Plus, 20.0, size_px, theme)
        .named(strings::COMPOSER_ADD_FILES_OR_LINKS, true, theme)
        .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::ToggleMenu(ComposerMenu::Attach),
        ))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{CursorStyle, Length, Styled, div, px};
    use wings_i18n::generated::strings;
    use wings_ui::Theme;

    use super::*;
    use crate::model::{ComposerState, record_click_actions};
    use crate::view::{CONTROL_SIZE_PX, render_composer};

    #[test]
    fn connection_notice_binds_retry_only_when_enabled() {
        let handler: ActionHandler = Rc::new(|_, _, _| {});
        assert_eq!(strings::DESKTOP_RESUME_RETRY, "Retry");
        for theme in [Theme::dark(), Theme::light()] {
            let with_retry = ConnectionNotice {
                message: "Homelab is unreachable".into(),
                can_retry: true,
                reconnecting: false,
            };
            assert_eq!(
                format_connection_notice_text(&with_retry),
                "Homelab is unreachable \u{b7} Updates and sending paused"
            );
            let (mut pill, actions) =
                record_click_actions(|| render_connection_notice(&with_retry, &theme, &handler));
            assert_eq!(pill.style().background, Some(theme.composer_fill().into()));
            assert_eq!(pill.style().text.color, Some(theme.status_danger()));
            assert_eq!(
                pill.style().size.width,
                None,
                "connection notice must shrink-wrap to content (no w_full)"
            );
            assert_eq!(
                pill.style().corner_radii.top_left,
                Some(px(radius::RADIUS_LG).into()),
                "connection notice uses rounded-lg (7.2px)"
            );
            assert_eq!(actions, vec![ComposerAction::RetryConnection]);

            let no_retry = ConnectionNotice {
                message: "Machine unreachable".into(),
                can_retry: false,
                reconnecting: false,
            };
            let (_, none) =
                record_click_actions(|| render_connection_notice(&no_retry, &theme, &handler));
            assert!(none.is_empty());

            let paused_exact = ConnectionNotice {
                message: strings::DESKTOP_CHAT_UPDATES_PAUSED.into(),
                can_retry: false,
                reconnecting: false,
            };
            assert_eq!(
                format_connection_notice_text(&paused_exact),
                strings::DESKTOP_CHAT_UPDATES_PAUSED
            );

            let reconnecting = ConnectionNotice {
                message: strings::DESKTOP_CHAT_RECONNECTING.into(),
                can_retry: true,
                reconnecting: true,
            };
            assert_eq!(
                format_connection_notice_text(&reconnecting),
                strings::DESKTOP_CHAT_RECONNECTING
            );
            let (mut rec_pill, rec_actions) =
                record_click_actions(|| render_connection_notice(&reconnecting, &theme, &handler));
            assert_eq!(rec_pill.style().text.color, Some(theme.text_muted()));
            assert_ne!(rec_pill.style().text.color, Some(theme.status_danger()));
            // Matches Desktop `connection-notice.tsx:46` (`{onRetry && <Button ...>}`): Retry renders
            // whenever the caller supplies `can_retry: true`, even while `reconnecting` is true.
            assert_eq!(rec_actions, vec![ComposerAction::RetryConnection]);

            let reconnecting_no_retry = ConnectionNotice {
                message: strings::DESKTOP_CHAT_RECONNECTING.into(),
                can_retry: false,
                reconnecting: true,
            };
            let (_, rec_none) = record_click_actions(|| {
                render_connection_notice(&reconnecting_no_retry, &theme, &handler)
            });
            assert!(rec_none.is_empty());

            let plain = render_composer(&ComposerState::default(), &theme, |_, _, _| {});
            let mut wrapped =
                wrap_with_connection_notice(plain, Some(&with_retry), &theme, &handler);
            assert_eq!(
                wrapped.style().max_size.width,
                Some(Length::Definite(px(COMPOSER_MAX_WIDTH_PX).into()))
            );
            let mut passthrough =
                wrap_with_connection_notice(div().w(px(123.0)), None, &theme, &handler);
            assert_eq!(
                passthrough.style().size.width,
                Some(Length::Definite(px(123.0).into()))
            );

            let (mut attach_off, attach_off_acts) = record_click_actions(|| {
                render_attach_button(true, CONTROL_SIZE_PX, &theme, &handler)
            });
            assert_eq!(attach_off.style().opacity, Some(theme.opacity_disabled()));
            assert_eq!(attach_off.style().mouse_cursor, Some(CursorStyle::Arrow));
            assert!(attach_off_acts.is_empty());

            let (_, attach_on_acts) = record_click_actions(|| {
                render_attach_button(false, CONTROL_SIZE_PX, &theme, &handler)
            });
            assert_eq!(
                attach_on_acts,
                vec![ComposerAction::ToggleMenu(ComposerMenu::Attach)]
            );
        }
    }
}
