//! Remote-setup form renderer for the first-run overlay (`remote-setup/first-run.tsx`).

use super::super::{
    FirstRunState, ProbeStatus, RemoteAuthMode, cancel, derive_provider_shape, go_back, submit,
};
use super::{BtnSpec, WsCx, alert_line, focus_btn, header_row, panel_shell};
use crate::workspace::WingsWorkspace;
use gpui::{
    AnyElement, Div, Entity, Focusable, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Styled, Window, div,
};
use wings_composer::ComposerInput;
use wings_i18n::first_run as copy;
use wings_i18n::format_install_sign_in_with;
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_ui::controls::ButtonVariant;
use wings_ui::icon::{icon, spinner};
use wings_ui::scale::px;
use wings_ui::theme::Theme;

fn stacked_field(
    label: &'static str,
    desc: impl Into<SharedString>,
    control: AnyElement,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_muted())
                .child(label),
        )
        .child(control)
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.text_muted())
                .child(desc.into()),
        )
}

fn input_box(
    selector: &'static str,
    input: &Entity<ComposerInput>,
    focused: bool,
    theme: &Theme,
) -> Div {
    let border = if focused {
        theme.focus_ring()
    } else {
        theme.border_field()
    };
    let target = input.clone();
    div()
        .debug_selector(move || selector.to_owned())
        .w_full()
        .min_w_0()
        .min_h(px(36.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(theme.field())
        .px(px(12.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |_, win, cx| {
            let h = target.read(cx).focus_handle(cx);
            win.focus(&h, cx);
        })
        .child(div().w_full().min_w_0().child(input.clone()))
}

fn render_oauth_section(st: &FirstRunState, theme: &Theme) -> Div {
    let line = |text: String| {
        div()
            .text_size(px(14.0))
            .line_height(px(20.0))
            .text_color(theme.text_primary())
            .child(text)
    };
    let body = if st.oauth_connected {
        div()
            .debug_selector(|| "first-run-oauth-connected".to_owned())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(icon(Icon::Check, 14.0, theme.text_brand()))
            .child(line(strings::INSTALL_AUTH_SIGNED_IN.to_owned()))
    } else {
        let (_, provider) = derive_provider_shape(&st.probe_providers);
        line(copy::sign_in_note(&provider))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .font_weight(Theme::weight_medium())
                .text_color(theme.text_muted())
                .child(strings::INSTALL_AUTH_TITLE),
        )
        .child(body)
}

/// What the one button says: the next thing it does, or what it is doing now.
pub(in crate::first_run) fn main_label(st: &FirstRunState) -> SharedString {
    if st.signing_in {
        copy::WAITING_FOR_SIGN_IN.into()
    } else if st.testing {
        copy::CHECKING.into()
    } else if needs_browser(st) {
        match derive_provider_shape(&st.probe_providers) {
            (true, _) => strings::INSTALL_SIGN_IN.into(),
            (false, provider) => format_install_sign_in_with(&provider).into(),
        }
    } else {
        copy::CONNECT.into()
    }
}

fn needs_browser(st: &FirstRunState) -> bool {
    st.auth_resolved && st.auth_mode == RemoteAuthMode::OAuth && !st.oauth_connected
}

fn footer(st: &FirstRunState, theme: &Theme, cx: &WsCx<'_>) -> Div {
    let ghost = |id, label: &'static str, on_click| {
        let spec = BtnSpec {
            id,
            label: label.into(),
            leading: None,
            variant: ButtonVariant::Ghost,
            disabled: false,
            focused: false,
            on_click: Some(on_click),
        };
        focus_btn(spec, theme, cx)
    };
    let ink = theme.text_on_primary();
    let leading = if st.busy() {
        Some(spinner(14.0, ink).into_any_element())
    } else {
        needs_browser(st).then(|| icon(Icon::ExternalLink, 14.0, ink).into_any_element())
    };
    let main = BtnSpec {
        id: "first-run-connect",
        label: main_label(st),
        leading,
        variant: ButtonVariant::Primary,
        // While busy it stays readable and focused; `submit` ignores an extra press.
        disabled: false,
        focused: false,
        on_click: Some(submit),
    };
    let mut right = div().flex().flex_row().items_center().gap(px(8.0));
    if st.busy() {
        right = right.child(ghost("first-run-cancel", strings::COMMON_CANCEL, cancel));
    }
    div()
        .mt(px(28.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(ghost(
            "first-run-back",
            strings::INSTALL_BACK_TO_SETUP,
            go_back,
        ))
        .child(right.child(focus_btn(main, theme, cx)))
}

pub(super) fn render_remote(
    ws: &WingsWorkspace,
    theme: &Theme,
    window: &Window,
    cx: &WsCx<'_>,
) -> Div {
    let st = &ws.first_run;
    let focused = |i: &Entity<ComposerInput>| i.focus_handle(cx).is_focused(window);
    let url_box = input_box(
        "first-run-url-input",
        &st.url_input,
        focused(&st.url_input),
        theme,
    )
    .into_any_element();
    let mut fields = div()
        .mt(px(24.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(stacked_field(
            strings::INSTALL_REMOTE_URL_TITLE,
            copy::ADDRESS_DESC,
            url_box,
            theme,
        ));
    match st.probe_status {
        ProbeStatus::Probing => {
            fields = fields.child(
                div()
                    .debug_selector(|| "first-run-probe-status".to_owned())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(14.0))
                    .text_color(theme.text_muted())
                    .child(spinner(16.0, theme.text_muted()))
                    .child(strings::INSTALL_PROBING),
            );
        }
        ProbeStatus::Error if st.error.is_none() => {
            fields = fields.child(alert_line(
                "first-run-probe-status",
                strings::INSTALL_PROBE_ERROR,
                theme,
            ));
        }
        _ => {}
    }
    if st.auth_resolved && st.auth_mode == RemoteAuthMode::OAuth {
        fields = fields.child(render_oauth_section(st, theme));
    }
    if st.auth_resolved && st.auth_mode == RemoteAuthMode::Token {
        let tok_box = input_box(
            "first-run-token-input",
            &st.token_input,
            focused(&st.token_input),
            theme,
        )
        .into_any_element();
        fields = fields.child(stacked_field(
            strings::INSTALL_TOKEN_TITLE,
            strings::INSTALL_TOKEN_DESC,
            tok_box,
            theme,
        ));
    }
    if let Some(err) = st.error.as_deref().filter(|e| !e.is_empty()) {
        fields = fields.child(alert_line("first-run-error", err.to_owned(), theme));
    }
    panel_shell(576.0, "first-run-remote-card", theme)
        .child(header_row(
            strings::INSTALL_REMOTE_SETUP_TITLE,
            copy::REMOTE_DESC,
            theme,
        ))
        .child(fields)
        .child(footer(st, theme, cx))
}
