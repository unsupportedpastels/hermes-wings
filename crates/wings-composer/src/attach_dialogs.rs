//! "Attach a URL" and "Prompt snippets" dialogs (`6ecdb1f` `composer/url-dialog.tsx`,
//! `composer/context-menu.tsx:143-190`).

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Deferred, Div, InteractiveElement, MouseButton, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::controls::{ButtonSize, ButtonVariant, button, icon_button};
use wings_ui::icon::icon;
use wings_ui::z_order;

use super::{AttachAction, PromptSnippet, url_reference};
use crate::model::{ActionHandler, ComposerAction, on_click_action};

/// Dialog width (`max-w-md` / `28rem`).
const DIALOG_MAX_WIDTH: f32 = 448.0;
const DIALOG_TOP_OFFSET: f32 = 128.0;
const FIELD_MIN_HEIGHT: f32 = 34.0;
/// Scheme example completing [`strings::COMPOSER_URL_HINT_PRE`].
const URL_SCHEME_EXAMPLE: &str = "https://…";

const CLOSE: ComposerAction = ComposerAction::Attach(AttachAction::CloseDialog);

fn dialog_card(
    title: &'static str,
    description: &'static str,
    title_icon: Option<Icon>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let heading = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .when_some(title_icon, |el, kind| {
                    el.child(icon(kind, 15.0, theme.text_secondary()))
                })
                .child(
                    div()
                        .text_size(px(font_size::PORTAL_TYPE_SECTION_SIZE))
                        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                        .font_weight(Theme::weight_semibold())
                        .child(title),
                ),
        )
        .child(
            icon_button("composer-dialog-close", Icon::Close, 14.0, 24.0, theme)
                .debug_selector(|| "composer-dialog-close".to_owned())
                .on_click(on_click_action(handler, CLOSE)),
        );
    div()
        .id("composer-dialog")
        .debug_selector(|| "composer-dialog".to_owned())
        .w_full()
        .max_w(px(DIALOG_MAX_WIDTH))
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .text_color(theme.text_primary())
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.floating())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .occlude()
        .child(heading)
        .child(
            div()
                .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
                .text_color(theme.text_secondary())
                .child(description),
        )
}

/// Wraps `card` in the click-away backdrop and centered modal layers.
fn dialog_layers(card: Stateful<Div>, theme: &Theme, handler: &ActionHandler) -> [Deferred; 2] {
    let close = Rc::clone(handler);
    let backdrop = z_order::deferred_layer(
        div()
            .id("composer-dialog-backdrop")
            .absolute()
            .inset_0()
            .bg(theme.transparent())
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                close(CLOSE, window, cx);
            }),
        z_order::MODAL_BACKDROP,
    );
    let content = z_order::deferred_layer(
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(DIALOG_TOP_OFFSET))
            .px(px(16.0))
            .child(card),
        z_order::MODAL_CONTENT,
    );
    [backdrop, content]
}

pub(super) fn build_url_card(
    input: AnyElement,
    value: &str,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let valid = url_reference(value).is_some();
    let field = div()
        .debug_selector(|| "composer-url-field".to_owned())
        .w_full()
        .min_w_0()
        .min_h(px(FIELD_MIN_HEIGHT))
        .px(px(10.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .cursor_text()
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.field())
        .border_1()
        .border_color(theme.border_field())
        .child(div().w_full().min_w_0().child(input));
    let hint = (!valid && !value.trim().is_empty()).then(|| {
        div()
            .debug_selector(|| "composer-url-hint".to_owned())
            .flex()
            .flex_wrap()
            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
            .text_color(theme.text_tertiary())
            .child(strings::COMPOSER_URL_HINT_PRE)
            .child(URL_SCHEME_EXAMPLE)
    });
    let submit = button(
        "composer-url-submit",
        strings::COMPOSER_ATTACH,
        ButtonVariant::Primary,
        ButtonSize::Sm,
        theme,
    )
    .debug_selector(|| "composer-url-submit".to_owned());
    let submit = if valid {
        let act = ComposerAction::Attach(AttachAction::SubmitUrl);
        submit.on_click(on_click_action(handler, act))
    } else {
        submit.opacity(theme.opacity_disabled()).cursor_default()
    };
    let cancel = button(
        "composer-url-cancel",
        strings::COMMON_CANCEL,
        ButtonVariant::Secondary,
        ButtonSize::Sm,
        theme,
    )
    .on_click(on_click_action(handler, CLOSE));
    dialog_card(
        strings::COMPOSER_ATTACH_URL_TITLE,
        strings::COMPOSER_ATTACH_URL_DESC,
        Some(Icon::Link),
        theme,
        handler,
    )
    .child(field)
    .children(hint)
    .child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(cancel)
            .child(submit),
    )
}

pub(super) fn build_snippets_card(theme: &Theme, handler: &ActionHandler) -> Stateful<Div> {
    let rows = PromptSnippet::ALL.into_iter().enumerate().map(|(idx, s)| {
        let hover_bg = theme.floating_hover();
        div()
            .id(("composer-snippet", idx))
            .debug_selector(move || format!("composer-snippet-{idx}"))
            .w_full()
            .flex()
            .items_start()
            .gap(px(10.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .cursor_pointer()
            .hover(move |el| el.bg(hover_bg))
            .on_click(on_click_action(
                handler,
                ComposerAction::Attach(AttachAction::InsertSnippet(s)),
            ))
            .child(div().flex_none().pt(px(2.0)).child(icon(
                Icon::MessageText,
                14.0,
                theme.text_tertiary(),
            )))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
                            .font_weight(Theme::weight_medium())
                            .child(s.label()),
                    )
                    .child(
                        div()
                            .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
                            .text_color(theme.text_tertiary())
                            .child(s.description()),
                    ),
            )
    });
    dialog_card(
        strings::COMPOSER_SNIPPETS_TITLE,
        strings::COMPOSER_SNIPPETS_DESC,
        None,
        theme,
        handler,
    )
    .child(div().flex().flex_col().gap(px(4.0)).children(rows))
}

/// Renders the URL dialog around the host-owned `input` currently holding `value`.
pub fn render_url_dialog(
    input: AnyElement,
    value: &str,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> [Deferred; 2] {
    let handler: ActionHandler = Rc::new(on_action);
    dialog_layers(
        build_url_card(input, value, theme, &handler),
        theme,
        &handler,
    )
}

/// Renders the Prompt snippets dialog.
pub fn render_snippets_dialog(
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> [Deferred; 2] {
    let handler: ActionHandler = Rc::new(on_action);
    dialog_layers(build_snippets_card(theme, &handler), theme, &handler)
}
