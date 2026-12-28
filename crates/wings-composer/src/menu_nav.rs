//! Bridges composer dropdown/context menus to [`wings_ui::menu_nav`].

use gpui::{
    Div, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::radius;
use wings_ui::menu::{
    menu_heading, menu_row, menu_section_label, menu_separator, menu_surface, menu_toggle_row,
};
use wings_ui::scale::px;
use wings_ui::{Theme, menu_nav};

use crate::menus::{EFFORT_MENU_WIDTH, build_effort_menu_heading, dismiss_on_outside};
use crate::model::{ActionHandler, ComposerAction, ComposerMenu, ComposerState, on_click_action};

/// Menu identifier for the Effort/Options dropdown.
pub(crate) const EFFORT_MENU_ID: &str = "composer-effort-menu";
/// Menu identifier for the Attach (`+`) dropdown.
pub(crate) const ATTACH_MENU_ID: &str = "composer-attach-menu";
/// Menu identifier for the More (`...`) dropdown.
pub(crate) const MORE_MENU_ID: &str = "composer-more-menu";
/// Menu identifier for the Voice options dropdown.
pub(crate) const VOICE_MENU_ID: &str = "composer-voice-menu";
/// Menu identifier for the composer right-click menu.
pub(crate) const CONTEXT_MENU_ID: &str = "composer-context-menu";

pub(crate) fn trigger_id(menu: ComposerMenu) -> Option<&'static str> {
    match menu {
        ComposerMenu::Effort => Some(EFFORT_MENU_ID),
        ComposerMenu::Attach => Some(ATTACH_MENU_ID),
        ComposerMenu::More => Some(MORE_MENU_ID),
        ComposerMenu::Voice => Some(VOICE_MENU_ID),
        _ => None,
    }
}

/// Attaches a zero-layout marker so the surface's `Div` and outer style stay unchanged.
pub(crate) fn wrap_surface(menu_id: &'static str, surface: Div) -> Div {
    surface.child(menu_nav::marker(menu_id))
}

/// Wraps a trigger slot so `Escape` can return focus to it when no input was focused.
pub(crate) fn wrap_trigger(menu: ComposerMenu, el: Div) -> Div {
    match trigger_id(menu) {
        Some(id) => div().child(menu_nav::track_trigger(id, el)),
        None => el,
    }
}

/// Wraps an interactive composer menu row so `Enter`/`Space` emits `action`.
pub(crate) fn row(
    menu_id: &'static str,
    label: impl Into<String>,
    action: ComposerAction,
    theme: &Theme,
    handler: &ActionHandler,
    el: impl IntoElement,
) -> menu_nav::NavRow {
    menu_nav::item(
        menu_id,
        label,
        theme.floating_hover(),
        menu_nav::weak_action(handler, action),
        el,
    )
}

/// Wraps a submenu-opening composer menu row so `Right`/`Enter`/`Space` emits `action`.
pub(crate) fn submenu_row(
    menu_id: &'static str,
    label: impl Into<String>,
    action: ComposerAction,
    theme: &Theme,
    handler: &ActionHandler,
    el: impl IntoElement,
) -> menu_nav::NavRow {
    let act = action.clone();
    row(menu_id, label, action, theme, handler, el).submenu(menu_nav::weak_action(handler, act))
}

/// Builds the Effort/Options menu surface wrapped in [`menu_nav`].
pub(crate) fn build_effort_surface(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let heading = match state.model_display.trim() {
        "" => strings::SHELL_MODEL_OPTIONS_EFFORT.to_owned(),
        m => format!("{} · {m}", strings::SHELL_MODEL_OPTIONS_EFFORT),
    };
    let mut s = menu_surface(theme)
        .w(px(EFFORT_MENU_WIDTH))
        .max_w(px(EFFORT_MENU_WIDTH))
        .overflow_hidden()
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .border_1()
        .border_color(theme.border_floating_menu())
        .debug_selector(|| EFFORT_MENU_ID.to_owned())
        .on_mouse_down_out(dismiss_on_outside(handler))
        .child(build_effort_menu_heading(heading, theme))
        .child(menu_separator(theme));
    if state.has_options() {
        let mut og = div()
            .flex()
            .flex_col()
            .debug_selector(|| "composer-options".to_owned())
            .child(menu_section_label(
                strings::SHELL_MODEL_OPTIONS_OPTIONS,
                theme,
            ));
        for (idx, &option) in state.options.iter().enumerate() {
            let key = option.kind_key();
            let act = ComposerAction::ToggleOption(option.toggled());
            let r = menu_toggle_row(
                ("composer-option", idx),
                option.label(),
                None,
                option.is_enabled(),
                theme,
            )
            .debug_selector(move || format!("composer-option-{key}"))
            .on_click(on_click_action(handler, act.clone()));
            og = og.child(row(EFFORT_MENU_ID, option.label(), act, theme, handler, r));
        }
        s = s.child(og);
        if !state.effort_levels.is_empty() {
            s = s.child(menu_separator(theme));
        }
    }
    if !state.effort_levels.is_empty() {
        let active = state.active_effort();
        s = s.child(menu_section_label(
            strings::SHELL_MODEL_OPTIONS_EFFORT,
            theme,
        ));
        for (idx, &level) in state.effort_levels.iter().enumerate() {
            let slug = level.wire_name();
            let act = ComposerAction::SelectEffort(level);
            let r = menu_row(
                ("effort-choice", idx),
                level.label(),
                None,
                active == Some(level),
                theme,
            )
            .debug_selector(move || format!("effort-choice-{slug}"))
            .on_click(on_click_action(handler, act.clone()));
            s = s.child(row(EFFORT_MENU_ID, level.label(), act, theme, handler, r));
        }
    } else if !state.has_options() {
        s = s.child(menu_heading(strings::SHELL_MODEL_OPTIONS_NO_OPTIONS, theme));
    }
    wrap_surface(EFFORT_MENU_ID, s)
}
