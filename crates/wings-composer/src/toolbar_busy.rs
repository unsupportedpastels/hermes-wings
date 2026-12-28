//! Ghost `Steer` and `Queue` toolbar buttons shown left of the primary `Stop` CTA while a turn
//! is busy, matching Hermes Desktop `584faaea58acf` (`portal-actions.tsx:92-128`,
//! `control-classes.ts:9-12`, `portal-composer.css:1150-1154`, `portal-controls.css:11-13,75-77`).

use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::radius;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::scale::px;

use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;
use crate::view::CONTROL_SIZE_PX;

/// Glyph size for ghost busy actions (`0.875rem` / `iconSize.sm` / `size-3.5` = `14px`,
/// `portal-actions.tsx:105,125`).
pub(super) const BUSY_ACTION_ICON_PX: f32 = 14.0;

struct GhostSpec {
    id: &'static str,
    kind: Icon,
    tip: &'static str,
    selector: &'static str,
    action: ComposerAction,
    radius_px: f32,
}

fn busy_ghost_button(
    spec: GhostSpec,
    disabled: bool,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let hover_bg = theme.control_hover();
    let active_bg = theme.control_pressed();
    let selector = spec.selector;
    // `control-classes.ts:9-12` (`GHOST_ICON_BTN`) uses `--ui-text-tertiary` at rest;
    // `portal-controls.css:75-77` keeps disabled controls mounted at `--portal-opacity-disabled`.
    div()
        .id(spec.id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(CONTROL_SIZE_PX))
        .rounded(px(spec.radius_px))
        .bg(theme.transparent())
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .when(disabled, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |st| st.bg(hover_bg))
                .active(move |st| st.bg(active_bg))
                .on_click(on_click_action(handler, spec.action))
        })
        .named_hoverable(spec.tip, !disabled, theme)
        .debug_selector(move || selector.to_owned())
        .child(icon(spec.kind, BUSY_ACTION_ICON_PX, theme.text_tertiary()))
}

/// Returns `true` when the primary CTA circle renders `Stop` (`portal-actions.tsx:129`:
/// the primary circle stays `Stop` for the entire busy turn, even when a draft payload exists).
pub(super) fn shows_primary_stop(state: &ComposerState) -> bool {
    state.busy
}

/// Returns the ghost `Steer` and `Queue` buttons placed left of the primary `Stop` circle
/// while `state.busy` and a payload exists (`portal-actions.tsx:94-128`).
///
/// While `state.send_disabled` (offline or re-attaching), matching ghost buttons stay mounted
/// and dimmed (`--portal-opacity-disabled`) with no click handler so the toolbar matches Desktop
/// and does not shift horizontally. While editing a queued row (`editing_id.is_some()`), both stay
/// hidden because `queue_glue` rejects `SteerDraft`/`QueueDraft` during inline edits.
pub(crate) fn render_busy_queue_actions(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Vec<AnyElement> {
    build_ghost_divs(state, theme, handler)
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

fn build_ghost_divs(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Vec<Stateful<Div>> {
    if !state.busy || state.queue_ui.editing_id.is_some() || !state.has_payload() {
        return Vec::new();
    }
    let disabled = state.send_disabled;
    let mut buttons = Vec::with_capacity(2);
    if state.queue_ui.can_steer_draft {
        // Desktop `portal-actions.tsx:98,105`: `<Codicon name="debug-step-over">` remaps to
        // `pixelarticons` `redo` (`pixel-icons.ts:250`); omitted from `portal-composer.css:1152`
        // so it inherits `--portal-radius-control` (`3px`, `portal-controls.css:12`).
        buttons.push(busy_ghost_button(
            GhostSpec {
                id: "composer-steer",
                kind: Icon::Redo,
                tip: s::COMPOSER_STEER,
                selector: "portal-composer-steer",
                action: ComposerAction::SteerDraft,
                radius_px: radius::PORTAL_RADIUS_CONTROL,
            },
            disabled,
            theme,
            handler,
        ));
    }
    if !state.queue_ui.card_waiting {
        // Desktop `portal-actions.tsx:109,118,125`: `<Layers3>` remaps to `section-copy`
        // (`Icon::Layers`, `pixel-icons.ts:92`); `.portal-composer-queue` gets
        // `--portal-radius-composer-control` (`10px`, `portal-composer.css:1152-1153`).
        buttons.push(busy_ghost_button(
            GhostSpec {
                id: "composer-queue",
                kind: Icon::Layers,
                tip: s::COMPOSER_QUEUE_MESSAGE,
                selector: "portal-composer-queue",
                action: ComposerAction::QueueDraft,
                radius_px: radius::PORTAL_RADIUS_COMPOSER_CONTROL,
            },
            disabled,
            theme,
            handler,
        ));
    }
    buttons
}

#[cfg(test)]
#[path = "toolbar_busy_tests.rs"]
mod tests;
