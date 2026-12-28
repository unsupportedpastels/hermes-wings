//! Phase 2 model-picker footer: optional follow-default, spinning disabled
//! Refresh, inline Add custom slug entry with provider choices, and Edit mode.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Div, FocusHandle, InteractiveElement, MouseButton, ParentElement, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_protocol::core::picker_usage::is_valid_custom_model_slug;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::menu::{menu_row_base, menu_separator};

use super::picker_section_heading;
use crate::menus::MODEL_FILTER_CONTROL_HEIGHT;
use crate::menus::model_picker::model_picker_p2::{PickerAction, custom_slug_targets};
use crate::menus::model_picker::{
    FooterRowSpec, PickerInks, active_search_focus, build_model_footer_row_h, build_search_caret,
    focus_and_dispatch, stop_mouse_down,
};
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};

fn build_refresh_row(
    options: &Rc<crate::model_search::Options>,
    open: bool,
    row_h: f32,
    refreshing: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let ink_90 = theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90);
    let hover_bg = theme.floating_hover();
    let glyph_ink = theme.text_tertiary();
    let glyph = if refreshing {
        spinner(spacing::PORTAL_ICON_SIZE, glyph_ink)
    } else {
        icon(Icon::UpdatesSync, spacing::PORTAL_ICON_SIZE, glyph_ink)
    };
    let mut row = menu_row_base(theme)
        .id("composer-model-refresh")
        .min_h(px(row_h))
        .debug_selector(move || {
            if refreshing {
                "composer-model-refresh composer-model-refresh-spinning".to_owned()
            } else {
                "composer-model-refresh".to_owned()
            }
        })
        .font_weight(Theme::weight_medium())
        .text_color(ink_90)
        .child(glyph)
        .child(strings::SHELL_MODEL_MENU_REFRESH_MODELS);
    row = if refreshing {
        row.opacity(theme.opacity_disabled()).cursor_default()
    } else {
        options
            .plain_row(row, handler, open)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(on_click_action(handler, ComposerAction::RefreshModels))
    };
    div().w_full().child(row)
}

fn build_inline_add_footer(
    state: &ComposerState,
    options: &Rc<crate::model_search::Options>,
    model_focus: Option<&FocusHandle>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let inks = PickerInks::from_theme(theme);
    let ink_60 = theme.token_color("portal-raw-ink-60", colors::PORTAL_RAW_INK_60);
    let targets = custom_slug_targets(state);
    let selected_prov = state
        .model_picker
        .p2
        .custom_provider
        .as_deref()
        .filter(|s| targets.iter().any(|(t, _)| t.eq_ignore_ascii_case(s)))
        .or_else(|| targets.first().map(|(s, _)| s.as_str()))
        .unwrap_or("")
        .to_owned();
    let slug = state.model_filter.trim().to_owned();
    let valid = is_valid_custom_model_slug(&slug) && !selected_prov.is_empty();
    let active_focus = active_search_focus(state, model_focus);

    let mut input_box = div()
        .id("composer-model-add-input")
        .flex()
        .items_center()
        .h(px(MODEL_FILTER_CONTROL_HEIGHT))
        .px(px(10.0))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(inks.i4)
        .border_1()
        .border_color(inks.i10)
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .debug_selector(|| "composer-model-add-input".to_owned());
    if slug.is_empty() {
        input_box = input_box
            .when_some(active_focus.clone(), |el, fh| {
                el.child(build_search_caret(Some(fh), theme.focus_ring()))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(ink_60)
                    .child(strings::MODEL_PICKER_CUSTOM_MODEL_PLACEHOLDER),
            );
    } else {
        input_box = input_box
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.text_primary())
                    .child(slug.clone()),
            )
            .when_some(active_focus, |el, fh| {
                el.child(build_search_caret(Some(fh), theme.focus_ring()))
            });
    }

    let mut pills = div().flex().flex_wrap().gap(px(4.0));
    for (pslug, pname) in &targets {
        let is_sel = pslug.eq_ignore_ascii_case(&selected_prov);
        let (bg, bdr, fg) = if is_sel {
            (
                theme.control_toggled(),
                theme.text_brand().opacity(0.5),
                theme.text_brand(),
            )
        } else {
            (theme.transparent(), inks.i10, theme.text_secondary())
        };
        let hover_bg = inks.i8;
        pills = pills.child(
            div()
                .id(format!("composer-model-add-prov:{pslug}"))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(radius::PORTAL_RADIUS_CHIP))
                .bg(bg)
                .border_1()
                .border_color(bdr)
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
                .font_weight(Theme::weight_medium())
                .text_color(fg)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_click(focus_and_dispatch(
                    handler,
                    model_focus,
                    ComposerAction::Picker(PickerAction::SelectCustomProvider(pslug.clone())),
                    true,
                ))
                .child(pname.clone()),
        );
    }

    let h_submit = options.guarded_pair(handler);
    let hover_cancel = inks.i8;
    let mut add_btn = div()
        .id(format!(
            "composer-model-add-submit:{}:{selected_prov}:{slug}",
            selected_prov.len()
        ))
        .px(px(12.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.control_toggled())
        .border_1()
        .border_color(theme.text_brand().opacity(0.5))
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .font_weight(Theme::weight_semibold())
        .text_color(theme.text_brand())
        .debug_selector(|| "composer-model-add-submit".to_owned())
        .child("Add");
    add_btn = if valid {
        add_btn
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, stop_mouse_down)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                h_submit(
                    ComposerAction::Picker(PickerAction::SubmitCustomModel {
                        provider: selected_prov.clone(),
                        id: slug.clone(),
                    }),
                    ComposerAction::SelectModelFrom {
                        provider: selected_prov.clone(),
                        id: slug.clone(),
                    },
                    window,
                    cx,
                );
            })
    } else {
        add_btn.opacity(theme.opacity_disabled()).cursor_default()
    };

    let cancel_btn = div()
        .id("composer-model-add-cancel")
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .border_1()
        .border_color(inks.i10)
        .text_size(px(font_size::PORTAL_TYPE_COMPACT_SIZE))
        .font_weight(Theme::weight_medium())
        .text_color(theme.text_secondary())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_cancel))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(focus_and_dispatch(
            handler,
            model_focus,
            ComposerAction::Picker(PickerAction::CancelCustomEntry),
            true,
        ))
        .child("Cancel");

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(8.0))
        .debug_selector(|| "composer-model-add-inline".to_owned())
        .child(picker_section_heading("Add custom model", theme))
        .child(input_box)
        .when(!targets.is_empty(), |el| el.child(pills))
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(cancel_btn)
                .child(add_btn),
        )
}

/// Builds the Phase 2 model-picker footer (normal, inline Add, or Edit visibility mode).
pub(crate) fn build_picker_footer(
    state: &ComposerState,
    model_focus: Option<&FocusHandle>,
    options: &Rc<crate::model_search::Options>,
    row_h: f32,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let p2 = &state.model_picker.p2;
    let r = |id, glyph, label, action, refocus| {
        options.plain_row(
            build_model_footer_row_h(
                FooterRowSpec {
                    id,
                    glyph,
                    label,
                    row_h,
                    action: Some(action),
                },
                refocus,
                theme,
                handler,
            ),
            handler,
            p2.open_submenu_key.is_some(),
        )
    };
    let mut col = div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .debug_selector(|| "composer-model-footer".to_owned())
        .child(menu_separator(theme));
    if p2.edit_mode {
        return col
            .child(r(
                "composer-model-edit-done",
                Icon::Check,
                strings::COMMON_DONE,
                ComposerAction::Picker(PickerAction::ToggleEditMode),
                model_focus,
            ))
            .child(r(
                "composer-model-edit-reset",
                Icon::CornerUpLeft,
                strings::MODEL_VISIBILITY_RESET_TO_DEFAULTS,
                ComposerAction::Picker(PickerAction::ResetVisibility),
                model_focus,
            ))
            .child(r(
                "composer-model-edit-settings",
                Icon::Settings,
                strings::TITLEBAR_OPEN_SETTINGS,
                ComposerAction::OpenModelSettings,
                None,
            ));
    }
    if p2.custom_entry_open {
        return col.child(build_inline_add_footer(
            state,
            options,
            model_focus,
            theme,
            handler,
        ));
    }
    if p2.can_follow_default {
        col = col.child(r(
            "composer-model-follow-default",
            Icon::CornerUpLeft,
            strings::SHELL_MODEL_MENU_FOLLOW_DEFAULT,
            ComposerAction::Picker(PickerAction::FollowDefaultModel),
            None,
        ));
    }
    col.child(build_refresh_row(
        options,
        p2.open_submenu_key.is_some(),
        row_h,
        state.model_picker.refreshing,
        theme,
        handler,
    ))
    .child(r(
        "composer-model-add-custom",
        Icon::Plus,
        strings::MODEL_PICKER_ADD_CUSTOM_MODEL_ACTION,
        ComposerAction::Picker(PickerAction::ToggleCustomEntry),
        model_focus,
    ))
    .child(r(
        "composer-model-edit",
        Icon::Settings,
        strings::SHELL_MODEL_MENU_EDIT_MODELS,
        ComposerAction::Picker(PickerAction::ToggleEditMode),
        model_focus,
    ))
}

/// Builds a reconnect row for an expired provider (`reauth:{slug}`).
pub(crate) fn build_expired_provider_row(
    flat_idx: usize,
    entry: &crate::menus::model_picker::model_picker_p2::ExpiredProviderRow,
    row_h: f32,
    active: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> gpui::Stateful<Div> {
    let act_bg = theme.token_color(
        "ui-control-active-background",
        colors::UI_CONTROL_ACTIVE_BACKGROUND,
    );
    let hover_bg = theme.floating_hover();
    let sub = match entry.email.as_deref().filter(|s| !s.is_empty()) {
        Some(email) => format!("Session expired \u{00b7} {email}"),
        None => "Session expired".to_owned(),
    };
    menu_row_base(theme)
        .id(format!("reauth:{}", entry.slug.trim().to_ascii_lowercase()))
        .min_h(px(row_h))
        .cursor_pointer()
        .when(active, |el| el.bg(act_bg))
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(move || format!("composer-model-reauth-{flat_idx}"))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::Picker(PickerAction::ReconnectProvider(entry.slug.clone())),
        ))
        .child(icon(
            Icon::Warning,
            spacing::PORTAL_ICON_SIZE,
            theme.status_warning(),
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_none()
                        .font_weight(Theme::weight_medium())
                        .text_color(theme.text_primary())
                        .child(entry.name.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                        .text_color(theme.status_warning())
                        .child(sub),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                .font_weight(Theme::weight_semibold())
                .text_color(theme.text_brand())
                .whitespace_nowrap()
                .child(strings::SHELL_MODEL_MENU_POOL_UNAVAILABLE),
        )
}

/// Builds a custom-slug candidate row (`Use <slug> on <Provider>`).
pub(crate) fn build_custom_target_row(
    flat_idx: usize,
    target: (&str, &str),
    model_id: &str,
    row_h: f32,
    active: bool,
    theme: &Theme,
    dispatch: (&Rc<crate::model_search::Options>, &ActionHandler),
) -> gpui::Stateful<Div> {
    let (provider_slug, provider_name) = target;
    let act_bg = theme.token_color(
        "ui-control-active-background",
        colors::UI_CONTROL_ACTIVE_BACKGROUND,
    );
    let hover_bg = theme.floating_hover();
    let run = dispatch.0.guarded_pair(dispatch.1);
    let slug_lc = provider_slug.trim().to_ascii_lowercase();
    let p = provider_slug.to_owned();
    let m = model_id.to_owned();
    menu_row_base(theme)
        .id(format!("custom:{}:{slug_lc}:{model_id}", slug_lc.len()))
        .min_h(px(row_h))
        .cursor_pointer()
        .when(active, |el| el.bg(act_bg))
        .hover(move |s| s.bg(hover_bg))
        .debug_selector(move || format!("composer-model-custom-{flat_idx}"))
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            run(
                ComposerAction::Picker(PickerAction::SubmitCustomModel {
                    provider: p.clone(),
                    id: m.clone(),
                }),
                ComposerAction::SelectModelFrom {
                    provider: p.clone(),
                    id: m.clone(),
                },
                window,
                cx,
            );
        })
        .child(icon(
            Icon::Plus,
            spacing::PORTAL_ICON_SIZE,
            theme.text_brand(),
        ))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .text_color(theme.text_primary())
                .child(format!("Use {model_id} on {provider_name}")),
        )
}

/// Builds a compact muted/warning line beneath a provider heading (limit / basis).
pub(crate) fn build_provider_notice_line(text: &str, warn: bool, theme: &Theme) -> Div {
    div()
        .w_full()
        .px(px(10.0))
        .pb(px(2.0))
        .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .text_color(if warn {
            theme.status_warning()
        } else {
            theme.text_tertiary()
        })
        .child(text.to_owned())
}

#[cfg(test)]
mod tests {
    use wings_i18n::generated::{get, strings};

    #[test]
    fn toolmodel_p25_edit_mode_footer_uses_generated_i18n_strings() {
        let src = include_str!("model_picker_footer.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        for raw in [
            "\"Done editing\"",
            "\"Reset to defaults\"",
            "\"Open settings\u{2026}\"",
            "\"Open settings\"",
        ] {
            assert!(
                !prod.contains(raw),
                "hardcoded English label {raw} found in model_picker_footer.rs"
            );
        }
        assert_eq!(Some(strings::COMMON_DONE), get("common.done"));
        assert_eq!(
            Some(strings::MODEL_VISIBILITY_RESET_TO_DEFAULTS),
            get("modelVisibility.resetToDefaults")
        );
        assert_eq!(
            Some(strings::TITLEBAR_OPEN_SETTINGS),
            get("titlebar.openSettings")
        );
        assert!(prod.contains("strings::COMMON_DONE"));
        assert!(prod.contains("strings::MODEL_VISIBILITY_RESET_TO_DEFAULTS"));
        assert!(prod.contains("strings::TITLEBAR_OPEN_SETTINGS"));
    }
}
