//! Trailing toolbar controls for the Portal composer: model pill, effort pill,
//! voice dictation split control, overflow `…` button, and primary Send/Stop button.
//! Geometry and responsive folding match `519585b`:
//! - `apps/desktop/src/app/chat/composer/portal/portal-composer.tsx` (lines 277–330)
//! - `apps/desktop/src/app/chat/composer/reasoning-pill.tsx` (lines 58, 92)
//! - `apps/desktop/src/app/chat/composer/portal/portal-voice-options-menu.tsx` (lines 71–80)
//! - `apps/desktop/src/app/redesign/portal-composer.css` (lines 1046–1240, 1763–1795)

use std::rc::Rc;

use gpui::{
    AnyElement, App, BorderStyle, Bounds, Div, Element, ElementId, FocusHandle, GlobalElementId,
    Hsla, InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton,
    ParentElement, Pixels, ShapedLine, SharedString, Stateful, StatefulInteractiveElement, Style,
    Styled, Svg, TextAlign, TextRun, Window, auto, div, prelude::FluentBuilder, quad, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::Theme;
use wings_ui::controls::icon_button;
use wings_ui::icon::icon;
use wings_ui::scale::{design, device_scale, px};
use wings_ui::tracked_text::{
    is_finite_bounds, sanitize_non_negative, shape_single, truncate_tracked_text,
};

#[path = "toolbar_busy.rs"]
mod toolbar_busy;
#[path = "toolbar_primary.rs"]
mod toolbar_primary;
#[path = "voice_anim.rs"]
mod voice_anim;

#[cfg(test)]
pub(crate) use self::toolbar_primary::render_send_button;
pub(crate) use self::voice_anim::{build_voice_tooltip, render_level_bars, render_level_bars_wide};
use self::voice_anim::{render_recording_button_content, render_transcribing_button_content};
use crate::connection_notice::style_pill_base;
use crate::menus::model_picker::stop_mouse_down;
use crate::menus::{
    ComposerAnchors, ComposerWidthTier, TriggerBounds, bind_trigger_bounds,
    render_effort_menu_with_handler, render_model_menu_with_handler, render_more_menu_with_handler,
};
use crate::model::{
    ActionHandler, ComposerAction, ComposerMenu, ComposerState, ModelOption, effort_pill_label,
    on_click_action,
};
use crate::names::Named;
use crate::view::CONTROL_SIZE_PX;

/// Height of model and effort pills inside the 36px control row (`2rem` / `32px`).
pub(crate) const PILL_HEIGHT_PX: f32 = 32.0;
/// Size of the effort pill's trailing chevron (`size-2.5` / `10px`, `reasoning-pill.tsx:92`).
pub(crate) const EFFORT_CARET_SIZE_PX: f32 = 10.0;
/// Width of the split voice-options chevron button beside the mic (`1.25rem` / `20px`,
/// `portal-composer.css:1157`).
pub(crate) const VOICE_TOGGLE_WIDTH_PX: f32 = 20.0;
/// Negative start margin tucking the split chevron under the 36px mic button's inner
/// glyph inset (`calc(0.125rem - (36px - 14px) / 2) = -9px`, `portal-composer.css:1158`).
pub(crate) const VOICE_TOGGLE_MARGIN_LEFT_PX: f32 = -9.0;
/// Trailing padding on `.portal-composer-voice` when the split chevron is shown
/// (`0.125rem` / `2px`, `portal-composer.css:1088`), giving `36 - 9 + 20 + 2 = 49px`.
pub(crate) const VOICE_SPLIT_PAD_RIGHT_PX: f32 = 2.0;
/// Minimum width requested by `.portal-composer-model` before `.portal-composer-actions`
/// wraps beneath it (`5.5rem` / `88px`, `portal-composer.css:1062`).
const MODEL_SLOT_MIN_WIDTH_PX: f32 = 88.0;
/// Size of the idle dictation mic glyph (`iconSize.sm` / `14px`, `28e866ada7`
/// `portal-mic-button.tsx:56`, `portal-composer.css:1163`).
const MIC_ICON_SIZE_PX: f32 = 14.0;
/// Size of the model pill's trailing chevron (`size-2.5` / `10px`, `28e866ada7`
/// `model-pill.tsx:327`).
const MODEL_CARET_SIZE_PX: f32 = EFFORT_CARET_SIZE_PX;

/// Zero-size sentinel mounted only while `ComposerMenu::Model` is open.
///
/// On each rising edge (`model_open: false -> true`, when GPUI initializes fresh element
/// state), allocates the picker's [`gpui::FocusHandle`] if absent and defers focusing and
/// refreshing until after `DrawPhase::Prepaint` ends. Calling `Window::focus` or
/// `Window::refresh` synchronously during `prepaint` is silently dropped by GPUI `0.3.0`
/// (`Window::refresh` checks `invalidator.not_drawing()`), which previously stranded a
/// newly opened picker without `track_focus` bound on its next frame and missed subsequent
/// `More -> Change model` reopens after `model_focus` had already been allocated.
struct ModelFocusGuard {
    sink: TriggerBounds,
}

impl Element for ModelFocusGuard {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        Some("composer-model-focus-guard".into())
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout_id = window.request_layout(Style::default(), [], cx);
        if let Some(id) = global_id {
            window.with_element_state::<bool, _>(id, |mounted, window| {
                if mounted.is_none() {
                    let was_missing = self.sink.model_focus().is_none();
                    let focus = self.sink.ensure_model_focus(cx);
                    if was_missing || !focus.is_focused(window) {
                        let sink = self.sink.clone();
                        window.defer(cx, move |window, cx| {
                            if sink.is_model_open() && sink.model_focus().as_ref() == Some(&focus) {
                                window.focus(&focus, cx);
                                window.refresh();
                            }
                        });
                    }
                }
                ((), true)
            });
        }
        (layout_id, ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

#[cfg(test)]
pub(crate) fn render_tools(
    s: &ComposerState,
    a: ComposerAnchors,
    b: Option<&TriggerBounds>,
    t: ComposerWidthTier,
    th: &Theme,
    h: &ActionHandler,
) -> Div {
    render_tools_with_models(s, a, b, t, th, h, None)
}

fn menu_slot(child: impl IntoElement) -> Div {
    div().flex_none().w_0().h_0().child(child)
}

fn aligned_tools_row() -> Div {
    div().flex().items_center().justify_end().gap(px(2.0))
}

pub(crate) fn render_tools_with_models(
    state: &ComposerState,
    anchors: ComposerAnchors,
    bounds_sink: Option<&TriggerBounds>,
    width_tier: ComposerWidthTier,
    theme: &Theme,
    handler: &ActionHandler,
    ordered_models: Option<&[&ModelOption]>,
) -> Div {
    let pill_open_bg = theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10);

    let more_open = state.open_menu == ComposerMenu::More;
    let fold_secondary = more_open || width_tier.folds_secondary();
    let stacks_body = width_tier.stacks_body();
    let locked = state.send_disabled;
    let model_open = state.open_menu == ComposerMenu::Model && !locked;
    if let Some(sink) = bounds_sink {
        sink.set_model_open(model_open);
    }
    // portal-composer.css:1786-1793: once effort folds into `…` (<= 520px), the model pill's
    // own caret reappears as the lane's dropdown cue.
    let show_model_caret = !state.shows_effort_picker() || fold_secondary;
    let model_pill = build_model_pill(state, show_model_caret, bounds_sink, theme, handler);
    let model_trigger = bind_trigger_bounds(
        div()
            .flex()
            .flex_shrink(1.0)
            .min_w_0()
            .max_w_full()
            .items_start()
            .child(model_pill)
            .when(model_open, |el| {
                el.child(
                    div()
                        .flex_none()
                        .w_0()
                        .h_0()
                        .when_some(bounds_sink.cloned(), |slot, sink| {
                            slot.child(ModelFocusGuard { sink })
                        })
                        .child(render_model_menu_with_handler(
                            state,
                            anchors.model,
                            bounds_sink,
                            ordered_models,
                            theme,
                            handler,
                        )),
                )
            }),
        ComposerMenu::Model,
        bounds_sink,
    );

    let effort_open = state.open_menu == ComposerMenu::Effort && !locked;
    let effort_ink = theme
        .text_primary()
        .opacity(if effort_open { 1.0 } else { 0.72 });
    let effort_chevron = if effort_open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    let effort_control = (state.shows_effort_picker() && !fold_secondary).then(|| {
        let short_effort = effort_pill_label(&state.effort_label).to_owned();
        let tip = effort_tip(&short_effort);
        let pill = style_pill_base("composer-effort-trigger", effort_open, locked, theme)
            .flex_none()
            .named(tip, !locked, theme)
            .when(!locked, |el| {
                el.on_click(on_click_action(
                    handler,
                    ComposerAction::ToggleMenu(ComposerMenu::Effort),
                ))
            })
            .when(!short_effort.is_empty(), |el| {
                el.child(build_effort_label(short_effort, effort_ink))
            })
            .child(icon(
                effort_chevron,
                EFFORT_CARET_SIZE_PX,
                effort_ink.opacity(0.5),
            ));
        let wrap = div().flex_none().flex().items_start().child(pill);
        let wrap = wrap.when(effort_open, |el| {
            let m = render_effort_menu_with_handler(state, anchors.effort, theme, handler);
            el.child(menu_slot(m))
        });
        bind_trigger_bounds(wrap, ComposerMenu::Effort, bounds_sink)
    });

    // portal-composer.css:1118-1121, 1763-1771: `.portal-composer-more-slot` stays
    // `display: none` above 520px; show it when `<= 520px` (or while open), after the mic
    // button (`portal-composer.tsx:287-312`), with effort and voice options folded in.
    let more_control = fold_secondary.then(|| {
        let more_btn = icon_button(
            "composer-more-trigger",
            Icon::MoreHorizontal,
            16.0,
            CONTROL_SIZE_PX,
            theme,
        )
        .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
        .debug_selector(|| "composer-more-trigger".to_owned())
        .when(more_open, |el| el.bg(pill_open_bg))
        .named(strings::COMPOSER_MORE_OPTIONS, true, theme)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .on_click(on_click_action(
            handler,
            ComposerAction::ToggleMenu(ComposerMenu::More),
        ));
        let wrap = div().flex_none().flex().items_start().child(more_btn);
        let wrap = wrap
            .when(more_open, |el| {
                el.child(menu_slot(render_more_menu_with_handler(
                    state,
                    anchors.more,
                    theme,
                    handler,
                )))
            })
            .when(effort_open, |el| {
                el.child(menu_slot(render_effort_menu_with_handler(
                    state,
                    anchors.more,
                    theme,
                    handler,
                )))
            });
        bind_trigger_bounds(wrap, ComposerMenu::More, bounds_sink)
    });

    let voice_toggle = (!fold_secondary).then(|| {
        let toggle = div()
            .flex_none()
            .child(render_voice_toggle(state, theme, handler));
        let toggle = toggle.when(state.open_menu == ComposerMenu::Voice && !locked, |el| {
            let menu = crate::voice_menu::render(state, anchors.more, theme, handler);
            el.child(menu_slot(menu))
        });
        bind_trigger_bounds(toggle, ComposerMenu::Voice, bounds_sink)
    });
    let voice_control = render_voice_cluster(state, voice_toggle, theme, handler);
    let busy = toolbar_busy::render_busy_queue_actions(state, theme, handler);
    let primary = toolbar_primary::render_primary(state, theme, handler, bounds_sink);

    if stacks_body {
        // portal-composer.css:1046-1074: wrap `actions` under `model` as one unit when
        // 5.5rem (88px) plus the action buttons cannot share the narrowed lane.
        let model_slot = aligned_tools_row()
            .flex_1()
            .min_w(px(MODEL_SLOT_MIN_WIDTH_PX))
            .max_w_full()
            .child(model_trigger);
        let actions_slot = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(voice_control)
            .when_some(more_control, |el, c| el.child(c))
            .children(busy)
            .child(primary);
        return aligned_tools_row()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .child(model_slot)
            .child(actions_slot);
    }

    aligned_tools_row()
        .flex_shrink(1.0)
        .min_w_0()
        .child(model_trigger)
        .when_some(effort_control, |el, c| el.child(c))
        .child(voice_control)
        .when_some(more_control, |el, c| el.child(c))
        .children(busy)
        .child(primary)
}

fn render_voice_cluster(
    state: &ComposerState,
    toggle: Option<Div>,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let recording = state.voice_active && !state.transcribing && !state.send_disabled;
    let cancel = recording.then(|| crate::voice_ui::render_cancel_dictation(theme, handler));
    let voice_btn = render_voice_button(state, theme, handler);
    let Some(toggle) = toggle else {
        return div()
            .flex_none()
            .flex()
            .items_center()
            .children(cancel)
            .child(voice_btn)
            .into_any_element();
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .pr(px(VOICE_SPLIT_PAD_RIGHT_PX))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .when(state.open_menu == ComposerMenu::Voice, |el| {
            el.bg(theme.token_color("portal-raw-ink-10", colors::PORTAL_RAW_INK_10))
        })
        .debug_selector(|| "portal-composer-voice".to_owned())
        .children(cancel)
        .child(voice_btn)
        .child(toggle)
        .into_any_element()
}

/// Interactive split voice-options chevron (`519585b` `portal-voice-options-menu.tsx:71-80`,
/// `portal-composer.css:1156-1162`). Emits `ToggleMenu(ComposerMenu::Voice)` when enabled,
/// and stays passive while `state.transcribing` is true.
pub(crate) fn render_voice_toggle(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let disabled = state.transcribing || state.send_disabled;
    let active = state.voice_active && !disabled;
    let hover_bg = theme.token_color("portal-raw-ink-4", colors::PORTAL_RAW_INK_4);
    let active_bg = theme.control_pressed();
    let caret = match state.open_menu {
        ComposerMenu::Voice => Icon::ChevronUp,
        _ => Icon::ChevronDown,
    };
    div()
        .id("composer-voice-toggle")
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(VOICE_TOGGLE_WIDTH_PX))
        .h(px(CONTROL_SIZE_PX))
        .ml(px(if active {
            0.0
        } else {
            VOICE_TOGGLE_MARGIN_LEFT_PX
        }))
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .when(disabled, |el| {
            el.cursor_default().opacity(theme.opacity_disabled())
        })
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(active_bg))
                .on_mouse_down(MouseButton::Left, stop_mouse_down)
                .on_click(on_click_action(
                    handler,
                    ComposerAction::ToggleMenu(ComposerMenu::Voice),
                ))
        })
        .named(strings::COMPOSER_VOICE_OPTIONS, !disabled, theme)
        .debug_selector(|| "portal-composer-voice-toggle".to_owned())
        .child(icon(caret, 12.0, theme.text_tertiary()))
}

/// Builds the composer toolbar dictation toggle button (`#composer-voice`).
///
/// While recording (`state.voice_active && !state.transcribing`), the control expands into
/// a pulsing brand pill containing an animated 24 Hz-capped equalizer waveform (`519585b`
/// `portal-mic-button.tsx:40-57`, `portal-composer.css:1524-1552`). While `state.transcribing`
/// is true, the button keeps its dimmed (`--portal-opacity-disabled`) pulsing spinner and
/// transcribing tooltip (`portal-controls.css:75-77`) while staying clickable
/// (`cursor_pointer()`) so `ComposerAction::ToggleVoice` cancels an in-flight transcription.
/// The idle state remains static with zero animations.
pub(crate) fn render_voice_button(
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let transcribing = state.transcribing;
    let active = state.voice_active && !transcribing;
    let idle_hover = theme.token_color("portal-raw-ink-4", colors::PORTAL_RAW_INK_4);
    let active_hover = theme.brand().opacity(0.28);
    let hover_bg = if active { active_hover } else { idle_hover };
    let active_bg = theme.control_pressed();

    // Offline recording cannot be transcribed; without a microphone there is nothing to record.
    let locked = state.send_disabled || state.voice.unavailable;
    let btn = div()
        .id("composer-voice")
        .debug_selector(|| "composer-voice".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .when(active, |el| {
            // 0.5-alpha hairline ring matching `portal-controls.css:68-71` `[aria-pressed='true']`,
            // expanding horizontally to hold the mic glyph and live waveform pill.
            el.h(px(CONTROL_SIZE_PX))
                .overflow_hidden()
                .border_1()
                .border_color(theme.text_brand().opacity(0.5))
                .when(!locked, |el| {
                    el.named(strings::COMPOSER_TURN_OFF_DICTATION, true, theme)
                })
        })
        .when(!active, |el| el.size(px(CONTROL_SIZE_PX)))
        .rounded(px(radius::PORTAL_RADIUS_COMPOSER_CONTROL))
        .bg(if active {
            theme.control_toggled()
        } else {
            theme.transparent()
        })
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .when(locked, |el| {
            el.opacity(theme.opacity_disabled()).cursor_default()
        })
        .when(!locked, |el| {
            el.when(transcribing, |el| {
                el.opacity(theme.opacity_disabled()).named(
                    strings::COMPOSER_TRANSCRIBING,
                    true,
                    theme,
                )
            })
            .cursor_pointer()
            .when(!active && !transcribing, |el| {
                el.named(strings::COMPOSER_DICTATE, true, theme)
            })
            .hover(move |s| s.bg(hover_bg))
            .active(move |s| s.bg(active_bg))
            .on_click(on_click_action(handler, ComposerAction::ToggleVoice))
        });

    if active {
        btn.child(render_recording_button_content(&state.voice.levels, theme))
    } else if transcribing {
        btn.child(render_transcribing_button_content(theme))
    } else {
        btn.child(idle_mic_icon(theme))
    }
}

/// `28e866ada7` `portal-mic-button.tsx:45, 56`, `control-classes.ts:11`, `lib/icons.ts:306`.
fn idle_mic_icon(theme: &Theme) -> Svg {
    icon(Icon::Mic, MIC_ICON_SIZE_PX, theme.text_tertiary())
}

/// `28e866ada7` `model-pill.tsx:327` (`size-2.5 shrink-0 opacity-50`).
fn model_pill_caret(open: bool, model_ink: Hsla) -> Svg {
    let caret = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    icon(caret, MODEL_CARET_SIZE_PX, model_ink.opacity(0.5))
}

/// `reasoning-pill.tsx:63`.
pub(crate) fn effort_tip(effort: &str) -> String {
    match effort {
        "" => strings::SHELL_MODEL_OPTIONS_EFFORT.to_owned(),
        level => format!("{}: {level}", strings::SHELL_MODEL_OPTIONS_EFFORT),
    }
}

/// Which provider serves the model (`model-pill.tsx:178`).
pub(crate) fn model_tip(state: &ComposerState) -> String {
    let model = state.model_display.trim();
    let active = state.available_models.iter().find(|m| m.is_selected);
    let provider = active.map_or("", |m| m.provider.trim());
    if model.is_empty() || provider.is_empty() {
        return strings::SHELL_STATUSBAR_SWITCH_MODEL.to_owned();
    }
    wings_i18n::generated::function_signature("shell.statusbar.providerModelTitle")
        .and_then(|sig| sig.split_once("=>"))
        .map_or_else(String::new, |(_, body)| {
            let body = body.trim().replace("{provider}", provider);
            body.replace("{model}", model)
        })
}

fn build_model_pill(
    state: &ComposerState,
    show_model_caret: bool,
    bounds_sink: Option<&TriggerBounds>,
    theme: &Theme,
    handler: &ActionHandler,
) -> Stateful<Div> {
    let locked = state.send_disabled;
    let model_open = state.open_menu == ComposerMenu::Model && !locked;
    let model_trimmed = state.model_display.trim();
    let model_empty = model_trimmed.is_empty();
    let model_label = if model_empty {
        strings::FIRST_RUN_GUIDE_MODEL
    } else {
        model_trimmed
    }
    .to_owned();
    let model_ink = if model_empty {
        theme.text_tertiary()
    } else {
        theme.token_color("portal-raw-ink-90", colors::PORTAL_RAW_INK_90)
    };
    let model_bounds = bounds_sink.cloned();
    let tip = model_tip(state);
    // model-pill.tsx:30-39 & portal-composer.css:1179-1182, 1245-1247: shrink (no max-w cap)
    // and keep `padding: 0 6px 0 10px` fixed even when the caret is hidden.
    style_pill_base("composer-model-trigger", model_open, locked, theme)
        .flex_shrink(1.0)
        .min_w_0()
        .max_w_full()
        .named(tip, !locked, theme)
        .when(!locked, |el| {
            el.on_click({
                let handler = Rc::clone(handler);
                move |_, window, cx| {
                    cx.stop_propagation();
                    if !model_open && let Some(sink) = model_bounds.as_ref() {
                        let focus = sink.ensure_model_focus(cx);
                        window.focus(&focus, cx);
                    }
                    handler(ComposerAction::ToggleMenu(ComposerMenu::Model), window, cx);
                }
            })
        })
        .child(
            div()
                .min_w_0()
                .flex_shrink(1.0)
                .truncate()
                .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
                .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .font_weight(Theme::weight_medium())
                .text_color(model_ink)
                .child(model_label),
        )
        .when(show_model_caret, |el| {
            el.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(model_pill_caret(model_open, model_ink)),
            )
        })
}

/// Paints the outer Portal focus outline (`2px solid color`, `1px` offset) around
/// `child` while `focus` holds window focus, with zero layout shift and no `.absolute()`.
pub(crate) struct FocusRing(
    pub(crate) AnyElement,
    pub(crate) FocusHandle,
    pub(crate) Hsla,
);

impl Element for FocusRing {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.0.request_layout(w, cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        self.0.prepaint(w, cx);
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(w, cx);
        if self.1.is_focused(w) {
            let (o, r, bw) = (
                crate::menus::model_picker::SEARCH_FOCUS_RING_OUTSET_PX,
                crate::menus::model_picker::SEARCH_FOCUS_RING_RADIUS_PX,
                px(spacing::PORTAL_FOCUS_RING_WIDTH),
            );
            w.paint_quad(quad(
                bounds.dilate(px(o)),
                px(r),
                self.2.opacity(0.0),
                bw,
                self.2,
                BorderStyle::Solid,
            ));
        }
    }
}

/// Device-pixel-rounded logical width matching GPUI's `AbsoluteLength::to_taffy`
/// (`round_half_toward_zero`), avoiding the single-leaf `.ceil()` on measured text.
pub(crate) fn effort_label_snapped_width(raw_w: f32, scale: f32) -> f32 {
    let w = sanitize_non_negative(raw_w);
    let scaled = w * scale;
    if !scale.is_finite() || scale <= 0.0 || !scaled.is_finite() {
        return w;
    }
    (scaled - 0.5).ceil().max(0.0) / scale
}

/// Returns `true` only when `bounds_w` is strictly tighter than the rounded slot width.
pub(crate) fn effort_label_needs_truncate(bounds_w: f32, raw_w: f32, scale: f32) -> bool {
    let snapped = effort_label_snapped_width(raw_w, scale);
    bounds_w.is_finite() && snapped > 0.0 && sanitize_non_negative(bounds_w) + 0.01 < snapped
}

pub(crate) fn effort_bounds_visible(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let hit = |p, pw, q, qw| {
        let (p, pw, q, qw) = (design(p), design(pw), design(q), design(qw));
        pw > 0.0 && qw >= 0.0 && (p + pw).is_finite() && p < q + qw && p + pw > q
    };
    is_finite_bounds(a)
        && hit(a.origin.x, a.size.width, b.origin.x, b.size.width)
        && hit(a.origin.y, a.size.height, b.origin.y, b.size.height)
}

pub(crate) struct EffortPillLabel(pub(crate) SharedString);
pub(crate) struct EffortSt(TextRun, Pixels, Pixels, f32, Option<ShapedLine>);

fn shape_effort_width(s: &str, fs: Pixels, run: &TextRun, w: &Window) -> f32 {
    if s.is_empty() {
        0.0
    } else {
        design(shape_single(s.into(), fs, run, w).width())
    }
}

impl Element for EffortPillLabel {
    type RequestLayoutState = EffortSt;
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, EffortSt) {
        let sn = |p| sanitize_non_negative(design(p));
        let (ts, rem) = (w.text_style(), w.rem_size());
        let fs = px(sn(ts.font_size.to_pixels(rem)));
        let lh = px(sn(ts.line_height_in_pixels(rem)));
        let run = ts.to_run(1);
        let line = (design(fs) > 0.0).then(|| shape_single(self.0.to_string(), fs, &run, w));
        let raw = line.as_ref().map_or(0.0, |l| sn(l.width()));
        // Definite `px(raw)` snaps via `AbsoluteLength::to_taffy` (round half-toward-zero)
        // rather than `request_measured_layout`'s per-leaf `.ceil()` (`Med` 29.44 -> 29px).
        let sz = size(px(raw).into(), lh.into());
        let min_size = size(px(0.0).into(), auto());
        let st = Style {
            size: sz,
            min_size,
            ..Style::default()
        };
        let id = w.request_layout(st, [], cx);
        (id, EffortSt(run, fs, lh, raw, line))
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        b: Bounds<Pixels>,
        st: &mut EffortSt,
        w: &mut Window,
        _: &mut App,
    ) {
        let (bw, bh) = (design(b.size.width), design(b.size.height));
        if !is_finite_bounds(b) || bw <= 0.0 || bh <= 0.0 || design(st.1) <= 0.0 {
            st.4 = None;
        } else if effort_label_needs_truncate(bw, st.3, device_scale(w)) {
            let first = self.0.lines().next().unwrap_or("");
            let cut =
                truncate_tracked_text(first, bw, "…", &|s| shape_effort_width(s, st.1, &st.0, w)).0;
            st.4 = (!cut.is_empty()).then(|| shape_single(cut, st.1, &st.0, w));
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        b: Bounds<Pixels>,
        st: &mut EffortSt,
        _: &mut (),
        w: &mut Window,
        cx: &mut App,
    ) {
        let vis = effort_bounds_visible(b, w.content_mask().bounds);
        if vis && let Some(line) = &st.4 {
            let _ = line.paint(b.origin, st.2, TextAlign::Left, None, w, cx);
        }
    }
}

pub(crate) fn build_effort_label(label: String, ink: Hsla) -> Div {
    let d = div().min_w_0().whitespace_nowrap().text_color(ink);
    d.text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(Theme::weight_medium())
        .child(EffortPillLabel(label.into()))
}

#[cfg(test)]
#[path = "toolbar_tests.rs"]
mod tests;
