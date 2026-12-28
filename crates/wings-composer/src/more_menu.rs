//! Deferred overflow (`More`) popover menu for the Portal composer.
//!
//! Structure, spacing, and copy match `519585b`:
//! - `apps/desktop/src/app/chat/composer/portal/portal-more-menu.tsx` (lines 62–169)
//! - `apps/desktop/src/components/ui/dropdown-menu.tsx` (`sideOffset = 4`, separator `-mx-1 my-1`)
//! - `apps/desktop/src/app/redesign/portal-floating.css` (lines 30–44, 88–143, 193–197, 215–258)

use gpui::{
    Anchor, App, Deferred, Div, InteractiveElement, MouseButton, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, Window, div, point, prelude::FluentBuilder,
};
use std::rc::Rc;
use wings_i18n::generated::{self, strings};
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_CHECK_SIZE_PX, MENU_MIN_WIDTH, MENU_PADDING, menu_row_base, menu_surface,
};
use wings_ui::scale::px;

use crate::menus::{MenuAnchor, dismiss_on_outside, model_picker, wrap_deferred_popover};
use crate::model::{ActionHandler, ComposerAction, ComposerMenu, ComposerState, on_click_action};

/// Minimum outer width of the `More` dropdown (`min-w-56` / `14rem` / `224px`,
/// `519585b` `portal-more-menu.tsx:80`). Row labels do not wrap, so the menu
/// expands to fit `Wake word "hey hermes"` (`~246px` outer / `244px` interior).
pub(crate) const MORE_MENU_MIN_WIDTH: f32 = MENU_MIN_WIDTH;
/// Maximum outer width of the `More` dropdown so long wake-word problem hints truncate
/// (`portal-more-menu.tsx:124`, `portal-composer-voice-hint truncate`).
pub(crate) const MORE_MENU_MAX_WIDTH: f32 = 300.0;
/// Vertical gap separating the `More` menu from its `…` trigger (`sideOffset = 4`,
/// `519585b` `dropdown-menu.tsx:394`).
pub(crate) const MORE_MENU_GAP_PX: f32 = 4.0;
/// Size of the trailing checkbox indicator tile (`1rem` / `16px`,
/// `519585b` `portal-floating.css:235-236`).
pub(crate) const MORE_MENU_CHECKBOX_SIZE_PX: f32 = 16.0;
/// Size of leading row glyphs inside Portal dropdown menus (`1rem` / `16px`,
/// `584faae` `components/ui/pixel-icon.css:13-26`, overriding `iconSize.sm` `14px`
/// from `portal-more-menu.tsx:121, 146`).
pub(crate) const MORE_MENU_ICON_PX: f32 = spacing::PORTAL_ICON_SIZE;
/// Default wake-word phrase when no custom phrase is configured
/// (`519585b` `portal-more-menu.tsx:62`).
const DEFAULT_WAKE_PHRASE: &str = "hey hermes";

/// Leading glyph for the `Change model` row (`portal-more-menu.tsx:92`
/// `<Codicon name="chip" />` -> `pixel-icons.ts:215` `cpu`).
pub(crate) const MORE_MENU_MODEL_ICON: Icon = Icon::Cpu;
/// Leading glyph for the `Effort` submenu trigger (`portal-more-menu.tsx:154`
/// `<Codicon name="brain" />` -> `pixel-icons.ts:202` `lightbulb`).
pub(crate) const MORE_MENU_EFFORT_ICON: Icon = Icon::Lightbulb;

/// Returns the wake-word toggle icon (`Icon::Headphone` while listening,
/// `Icon::VolumeX` when idle), matching `584faae` `portal-more-menu.tsx:121`:
/// `Ear` / `EarOff` are `shellIcon(...)` wrappers (`lib/icons.ts:189-190`) that
/// resolve to `pixelarticons` `headphone` / `volume-x` in Portal mode
/// (`components/ui/pixel-icon.tsx:44-76`, `lib/pixel-icons.ts:68-69`).
pub(crate) const fn wake_word_icon(enabled: bool) -> Icon {
    if enabled {
        Icon::Headphone
    } else {
        Icon::VolumeX
    }
}

/// Returns the read-replies-aloud toggle icon (`Icon::Volume2` when enabled,
/// `Icon::VolumeX` when muted), matching `584faae`
/// `portal-more-menu.tsx:146` (`Volume2` / `VolumeX` -> `lib/pixel-icons.ts:163,165`).
pub(crate) const fn speak_replies_icon(enabled: bool) -> Icon {
    if enabled {
        Icon::Volume2
    } else {
        Icon::VolumeX
    }
}

/// The phrase the gateway listens for, or the usual one until it has said so.
pub(crate) fn wake_phrase(state: &ComposerState) -> &str {
    match state.wake_phrase.as_str() {
        "" => DEFAULT_WAKE_PHRASE,
        phrase => phrase,
    }
}

/// Formats `composer.wakeWord` from `wings_i18n::generated::FUNCTIONS`
/// (`519585b` `i18n/en.ts:3664`).
pub(crate) fn wake_word_label(phrase: &str) -> String {
    generated::function_signature("composer.wakeWord")
        .and_then(|sig| sig.split_once("=>").map(|(_, body)| body.trim()))
        .map_or_else(
            || format!("Wake word \"{phrase}\""),
            |template| template.replace("{phrase}", phrase),
        )
}

/// Renders the compact overflow actions popover anchored above the More trigger.
pub fn render_more_menu(
    state: &ComposerState,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    render_more_menu_with_handler(state, MenuAnchor::InPlace, theme, &handler)
}

/// Renders the compact overflow actions popover with an explicit [`MenuAnchor`].
pub fn render_more_menu_anchored(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    on_action: impl Fn(ComposerAction, &mut Window, &mut App) + 'static,
) -> Deferred {
    let handler: ActionHandler = Rc::new(on_action);
    render_more_menu_with_handler(state, anchor, theme, &handler)
}

pub(crate) fn render_more_menu_with_handler(
    state: &ComposerState,
    anchor: MenuAnchor,
    theme: &Theme,
    handler: &ActionHandler,
) -> Deferred {
    let surface = build_more_menu_surface(state, theme, handler);
    wrap_deferred_popover(
        anchor,
        Anchor::BottomRight,
        Anchor::TopRight,
        point(px(0.0), px(-MORE_MENU_GAP_PX)),
        surface,
    )
}

/// Builds an edge-to-edge 1px hairline separator (`-mx-1 my-1 h-px`,
/// `519585b` `dropdown-menu.tsx:507`, `portal-floating.css:194-197`).
pub(crate) fn build_more_separator(theme: &Theme) -> Div {
    div()
        .flex_none()
        .my(px(4.0))
        .mx(px(-MENU_PADDING))
        .h(px(1.0))
        .bg(theme.border_hairline())
}

/// Builds the 16×16px trailing checkbox tile used by Portal dropdown checkbox items
/// (`519585b` `portal-floating.css:226-258`).
pub(crate) fn build_more_checkbox(checked: bool, theme: &Theme) -> Div {
    let base = div()
        .flex_none()
        .size(px(MORE_MENU_CHECKBOX_SIZE_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL));
    if checked {
        base.flex()
            .items_center()
            .justify_center()
            .bg(theme.brand())
            .child(icon(Icon::Check, MENU_CHECK_SIZE_PX, theme.text_on_brand()))
    } else {
        base.border_1().border_color(theme.border_strong())
    }
}

struct CheckboxRow<'a> {
    id: &'static str,
    glyph: Icon,
    label: String,
    checked: bool,
    disabled: bool,
    hint: Option<&'a str>,
    action: ComposerAction,
}

fn build_more_checkbox_row(
    row: CheckboxRow<'_>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.floating_hover();
    let id = row.id;
    let body = if let Some(hint) = row.hint {
        let micro = font_size::PORTAL_TYPE_MICRO_SIZE;
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .flex_1()
            .child(div().truncate().child(row.label.clone()))
            .child(
                div()
                    .debug_selector(|| "composer-more-wake-hint".to_owned())
                    .truncate()
                    .text_size(px(micro))
                    .line_height(px(micro * 1.35))
                    .text_color(theme.text_tertiary())
                    .child(hint.to_owned()),
            )
    } else {
        div().whitespace_nowrap().child(row.label.clone())
    };
    menu_row_base(theme)
        .id(id)
        .debug_selector(move || id.to_owned())
        .when(row.hint.is_some(), |el| el.py(px(4.0)))
        .when(row.disabled, |el| {
            el.cursor_default().opacity(theme.opacity_disabled())
        })
        .when(!row.disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(on_click_action(handler, row.action))
        })
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .role(gpui::accesskit::Role::MenuItemCheckBox)
        .aria_label(row.label)
        .aria_toggled(row.checked.into())
        .child(icon(row.glyph, MORE_MENU_ICON_PX, theme.text_tertiary()))
        .child(body)
        .child(
            div()
                .flex_none()
                .ml_auto()
                .flex()
                .items_center()
                .child(build_more_checkbox(row.checked, theme)),
        )
}

/// Builds the Portal `More` dropdown surface (`519585b` `portal-more-menu.tsx:80-169`).
///
/// Contains five 32px rows separated by three 9px hairlines (`197px` outer height in dark
/// mode, `195px` interior): `Change model`, `Wake word "hey hermes"`, `Read replies aloud`,
/// `Effort` (when `state.shows_effort_picker()`), and `Voice settings ›`.
///
/// Dictation stays on `#composer-voice` in the composer toolbar (`portal-composer.tsx:288-296`),
/// which is not hidden below `520px`.
///
/// Leading icons match the pinned `584faae` Portal `pixelarticons`
/// mappings in `apps/desktop/src/lib/pixel-icons.ts`: `chip` -> `Cpu`,
/// `Ear`/`EarOff` -> `Headphone`/`VolumeX`, `Volume2`/`VolumeX` ->
/// `Volume2`/`VolumeX`, and `brain` -> `Lightbulb`.
pub(crate) fn build_more_menu_surface(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let hover_bg = theme.floating_hover();
    let icon_ink = theme.text_tertiary();

    let change_model = menu_row_base(theme)
        .id("composer-more-model")
        .debug_selector(|| "composer-more-model".to_owned())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::ToggleMenu(ComposerMenu::Model),
        ))
        .child(icon(MORE_MENU_MODEL_ICON, MORE_MENU_ICON_PX, icon_ink))
        .child(
            div()
                .whitespace_nowrap()
                .child(strings::COMPOSER_CHANGE_MODEL),
        );

    let wake_label = wake_word_label(wake_phrase(state));
    let wake_hint = Some(state.wake_notice.trim()).filter(|h| !h.is_empty());
    let wake_word = build_more_checkbox_row(
        CheckboxRow {
            id: "composer-more-wake-word",
            glyph: wake_word_icon(state.wake_word_enabled),
            label: wake_label.clone(),
            checked: state.wake_word_enabled,
            disabled: state.wake_word_pending,
            hint: wake_hint,
            action: ComposerAction::ToggleWakeWord,
        },
        theme,
        handler,
    );

    let speak_replies = build_more_checkbox_row(
        CheckboxRow {
            id: "composer-more-speak-replies",
            glyph: speak_replies_icon(state.speak_replies),
            label: strings::COMPOSER_SPEAK_REPLIES.to_owned(),
            checked: state.speak_replies,
            disabled: false,
            hint: None,
            action: ComposerAction::ToggleSpeakReplies,
        },
        theme,
        handler,
    );

    let voice_settings = menu_row_base(theme)
        .id("composer-more-voice-settings")
        .debug_selector(|| "composer-more-voice-settings".to_owned())
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .on_click(on_click_action(handler, ComposerAction::OpenVoiceSettings))
        .child(
            div()
                .whitespace_nowrap()
                .child(strings::COMPOSER_VOICE_SETTINGS),
        )
        .child(div().flex_none().ml_auto().text_color(icon_ink).child("›"));

    let mid = crate::menu_nav::MORE_MENU_ID;
    let change_model = crate::menu_nav::row(
        mid,
        strings::COMPOSER_CHANGE_MODEL,
        ComposerAction::ToggleMenu(ComposerMenu::Model),
        theme,
        handler,
        change_model,
    );
    let wake_word = if state.wake_word_pending {
        wings_ui::menu_nav::disabled_item(mid, wake_label, wake_word)
    } else {
        crate::menu_nav::row(
            mid,
            wake_label,
            ComposerAction::ToggleWakeWord,
            theme,
            handler,
            wake_word,
        )
    };
    let speak_replies = crate::menu_nav::row(
        mid,
        strings::COMPOSER_SPEAK_REPLIES,
        ComposerAction::ToggleSpeakReplies,
        theme,
        handler,
        speak_replies,
    );
    let voice_settings = crate::menu_nav::submenu_row(
        mid,
        strings::COMPOSER_VOICE_SETTINGS,
        ComposerAction::OpenVoiceSettings,
        theme,
        handler,
        voice_settings,
    );

    let surface = menu_surface(theme)
        .min_w(px(MORE_MENU_MIN_WIDTH))
        .max_w(px(MORE_MENU_MAX_WIDTH))
        .debug_selector(|| "composer-more-menu".to_owned())
        .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
        .on_mouse_down_out(dismiss_on_outside(handler))
        .child(change_model)
        .child(build_more_separator(theme))
        .child(wake_word)
        .child(speak_replies)
        .when(state.shows_effort_picker(), |el| {
            let effort = menu_row_base(theme)
                .id("composer-more-effort")
                .debug_selector(|| "composer-more-effort".to_owned())
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, model_picker::stop_mouse_down)
                .on_click(on_click_action(
                    handler,
                    ComposerAction::ToggleMenu(ComposerMenu::Effort),
                ))
                .child(icon(MORE_MENU_EFFORT_ICON, MORE_MENU_ICON_PX, icon_ink))
                .child(
                    div()
                        .whitespace_nowrap()
                        .child(strings::SHELL_MODEL_OPTIONS_EFFORT),
                )
                .child(
                    div()
                        .flex_none()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .child(icon(
                            Icon::ChevronRight,
                            spacing::PORTAL_ICON_SIZE,
                            icon_ink,
                        )),
                );
            let effort = crate::menu_nav::submenu_row(
                mid,
                strings::SHELL_MODEL_OPTIONS_EFFORT,
                ComposerAction::ToggleMenu(ComposerMenu::Effort),
                theme,
                handler,
                effort,
            );
            el.child(build_more_separator(theme)).child(effort)
        })
        .child(build_more_separator(theme))
        .child(voice_settings);
    crate::menu_nav::wrap_surface(mid, surface)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EffortLevel, EffortOption};
    use gpui::{CursorStyle, IntoElement};

    fn state_with_effort() -> ComposerState {
        ComposerState {
            effort_levels: vec![EffortLevel::Low, EffortLevel::Medium],
            options: vec![EffortOption::Thinking(true)],
            ..ComposerState::default()
        }
    }

    #[test]
    fn more_menu_uses_exact_portal_row_icons() {
        assert_eq!(MORE_MENU_MODEL_ICON, Icon::Cpu);
        assert_eq!(wake_word_icon(false), Icon::VolumeX);
        assert_eq!(wake_word_icon(true), Icon::Headphone);
        assert_eq!(speak_replies_icon(false), Icon::VolumeX);
        assert_eq!(speak_replies_icon(true), Icon::Volume2);
        assert_eq!(MORE_MENU_EFFORT_ICON, Icon::Lightbulb);
    }

    #[test]
    fn more_menu_matches_portal_geometry_copy_and_handler_count() {
        use gpui::FontWeight;

        assert_eq!(MORE_MENU_MODEL_ICON, Icon::Cpu);
        assert_eq!(wake_word_icon(false), Icon::VolumeX);
        assert_eq!(wake_word_icon(true), Icon::Headphone);
        assert_eq!(speak_replies_icon(false), Icon::VolumeX);
        assert_eq!(speak_replies_icon(true), Icon::Volume2);
        assert_eq!(MORE_MENU_EFFORT_ICON, Icon::Lightbulb);
        let mut state = ComposerState::default();
        assert_eq!(wake_phrase(&state), "hey hermes");
        state.wake_phrase = "computer".into();
        assert_eq!(
            wake_word_label(wake_phrase(&state)),
            "Wake word \"computer\""
        );
        assert_eq!(wake_word_label("hey hermes"), "Wake word \"hey hermes\"");
        assert_eq!(strings::COMPOSER_CHANGE_MODEL, "Change model");
        assert_eq!(strings::COMPOSER_SPEAK_REPLIES, "Read replies aloud");
        assert_eq!(strings::SHELL_MODEL_OPTIONS_EFFORT, "Effort");
        assert_eq!(strings::COMPOSER_VOICE_SETTINGS, "Voice settings");
        assert_eq!(MORE_MENU_ICON_PX, 16.0);
        assert_eq!(MORE_MENU_ICON_PX, spacing::PORTAL_ICON_SIZE);

        for theme in [Theme::dark(), Theme::light()] {
            let mut sep = build_more_separator(&theme);
            assert_eq!(sep.style().size.height, Some(px(1.0).into()));
            assert_eq!(sep.style().margin.top, Some(px(4.0).into()));
            assert_eq!(sep.style().margin.left, Some(px(-MENU_PADDING).into()));
            assert_eq!(sep.style().margin.right, Some(px(-MENU_PADDING).into()));
            assert_eq!(sep.style().background, Some(theme.border_hairline().into()));
            let _ = sep.into_any_element();

            let mut unchecked = build_more_checkbox(false, &theme);
            assert_eq!(unchecked.style().size.width, Some(px(16.0).into()));
            assert_eq!(unchecked.style().size.height, Some(px(16.0).into()));
            assert_eq!(unchecked.style().border_widths.top, Some(px(1.0).into()));
            assert_eq!(unchecked.style().border_color, Some(theme.border_strong()));
            assert_eq!(unchecked.style().background, None);
            let _ = unchecked.into_any_element();

            let mut checked = build_more_checkbox(true, &theme);
            assert_eq!(checked.style().size.width, Some(px(16.0).into()));
            assert_eq!(checked.style().border_widths.top, None);
            assert_eq!(checked.style().background, Some(theme.brand().into()));
            let _ = checked.into_any_element();

            let row_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut row = build_more_checkbox_row(
                CheckboxRow {
                    id: "composer-more-wake-word",
                    glyph: Icon::VolumeX,
                    label: wake_word_label("hey hermes"),
                    checked: false,
                    disabled: false,
                    hint: None,
                    action: ComposerAction::ToggleWakeWord,
                },
                &theme,
                &row_handler,
            );
            assert_eq!(row.style().mouse_cursor, Some(CursorStyle::PointingHand));
            assert_eq!(row.style().min_size.height, Some(px(32.0).into()));
            assert_eq!(row.style().text.font_weight, Some(FontWeight(500.0)));
            assert_eq!(Rc::strong_count(&row_handler), 2);
            let _ = row.into_any_element();

            let pending_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut pending_row = build_more_checkbox_row(
                CheckboxRow {
                    id: "composer-more-wake-word",
                    glyph: Icon::Headphone,
                    label: wake_word_label("hey hermes"),
                    checked: true,
                    disabled: true,
                    hint: Some("Another surface owns the listener"),
                    action: ComposerAction::ToggleWakeWord,
                },
                &theme,
                &pending_handler,
            );
            assert_eq!(pending_row.style().mouse_cursor, Some(CursorStyle::Arrow));
            assert_eq!(pending_row.style().opacity, Some(theme.opacity_disabled()));
            assert_eq!(pending_row.style().padding.top, Some(px(4.0).into()));
            assert_eq!(Rc::strong_count(&pending_handler), 1);
            let _ = pending_row.into_any_element();

            // Fresh handlers because GPUI keeps child AnyElements in a thread-local arena.
            // With effort: dismiss + Change model + Wake word + Read aloud + Effort + Voice settings = 6 (+1).
            let with_effort_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut surface =
                build_more_menu_surface(&state_with_effort(), &theme, &with_effort_handler);
            assert_eq!(Rc::strong_count(&with_effort_handler), 7);
            assert_eq!(
                surface.style().min_size.width,
                Some(px(MORE_MENU_MIN_WIDTH).into())
            );
            assert_eq!(
                surface.style().max_size.width,
                Some(px(MORE_MENU_MAX_WIDTH).into())
            );
            assert_eq!(surface.style().padding.top, Some(px(MENU_PADDING).into()));
            assert_eq!(
                surface.style().border_widths.top,
                theme.is_dark().then(|| px(1.0).into())
            );
            assert_eq!(MORE_MENU_GAP_PX.to_bits(), 4.0_f32.to_bits());
            let _ = surface.into_any_element();

            // Without effort: dismiss + Change model + Wake word + Read aloud + Voice settings = 5 (+1).
            let no_effort_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut no_effort = build_more_menu_surface(
                &ComposerState {
                    wake_word_enabled: true,
                    ..ComposerState::default()
                },
                &theme,
                &no_effort_handler,
            );
            assert_eq!(Rc::strong_count(&no_effort_handler), 6);
            assert_eq!(no_effort.style().text.font_weight, Some(FontWeight(500.0)));
            let _ = no_effort.into_any_element();

            // Pending wake word omits its click handler, dropping the count from 7 to 6.
            let pending_surface_handler: ActionHandler = Rc::new(|_, _, _| {});
            let mut pending_surface_state = state_with_effort();
            pending_surface_state.wake_word_pending = true;
            let _pending_surface =
                build_more_menu_surface(&pending_surface_state, &theme, &pending_surface_handler)
                    .into_any_element();
            assert_eq!(Rc::strong_count(&pending_surface_handler), 6);
            assert_eq!(wake_word_icon(true).name(), "headphone");
            assert_eq!(wake_word_icon(false).name(), "volume-x");
            assert_eq!(speak_replies_icon(true).name(), "volume-2");
            assert_eq!(speak_replies_icon(false).name(), "volume-x");
        }
    }
}
