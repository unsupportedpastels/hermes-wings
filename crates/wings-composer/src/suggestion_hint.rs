//! Inline `Tab` prompt-suggestion hint overlay and placeholder clip geometry.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, MouseButton, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement, Styled, TextRun, Window, div, point, size,
};
use wings_i18n::generated::strings;
use wings_tokens::generated::line_height_px;
use wings_ui::Theme;
use wings_ui::controls::keycap;
use wings_ui::scale::{chat_px, design, px};

use crate::input_element::{positive_px, sanitize_placeholder};
use crate::model::{ActionHandler, ComposerAction, ComposerState, on_click_action};
use crate::names::Named;

/// Trailing width reserved for the inline `Tab` hint (`2.5rem` / `40px`).
pub(crate) const SUGGESTION_HINT_RESERVE_PX: f32 = 40.0;
/// Leading horizontal gap between the suggestion text and the `Tab` keycap (`6px`).
pub(crate) const SUGGESTION_HINT_GAP_PX: f32 = 6.0;
/// Hardware keycap label shown inside the ghost-suggestion hint pill.
pub(crate) const SUGGESTION_KEYCAP_LABEL: &str = "Tab";
/// Compact font size and line height for the ghost `Tab` keycap (`10px`).
pub(crate) const SUGGESTION_KEYCAP_TEXT_PX: f32 = 10.0;
/// Slot identifier used for element identity and debug bounds lookup.
const SUGGESTION_HINT_SLOT: &str = "composer-prompt-suggestion-hint";

fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Returns placeholder clip bounds, reserving `SUGGESTION_HINT_RESERVE_PX` on the right when active.
pub(crate) fn placeholder_clip_bounds(
    bounds: Bounds<Pixels>,
    has_suggestion: bool,
) -> Bounds<Pixels> {
    if !has_suggestion {
        return bounds;
    }
    let width = (finite_non_neg(design(bounds.size.width)) - SUGGESTION_HINT_RESERVE_PX).max(0.0);
    Bounds::new(bounds.origin, size(px(width), bounds.size.height))
}

/// Computes the clamped left offset (in pixels) for the `Tab` hint relative to the editor origin.
pub(crate) fn hint_left_px(text_width: f32, field_width: f32, pill_width: f32) -> f32 {
    let text_w = finite_non_neg(text_width);
    let field_w = finite_non_neg(field_width);
    let reserve = finite_non_neg(pill_width).max(SUGGESTION_HINT_RESERVE_PX);
    text_w.min((field_w - reserve).max(0.0)).max(0.0)
}

fn render_suggestion_badge(theme: &Theme) -> Div {
    keycap(SUGGESTION_KEYCAP_LABEL, theme)
        .bg(theme.keycap_fill().opacity(0.75))
        .border_color(theme.border_hairline().opacity(0.80))
        .text_color(theme.text_primary().opacity(0.38))
        .text_size(px(SUGGESTION_KEYCAP_TEXT_PX))
        .line_height(px(SUGGESTION_KEYCAP_TEXT_PX))
        .font_weight(Theme::weight_regular())
}

fn render_suggestion_pill(
    theme: &Theme,
    handler: &ActionHandler,
    bounds: Option<&crate::menus::TriggerBounds>,
) -> AnyElement {
    crate::menus::draft_control(div().id(SUGGESTION_HINT_SLOT), SUGGESTION_HINT_SLOT, bounds)
        .debug_selector(|| SUGGESTION_HINT_SLOT.to_owned())
        .occlude()
        .flex()
        .items_center()
        .pl(px(SUGGESTION_HINT_GAP_PX))
        .h(chat_px(line_height_px::PORTAL_TYPE_COMPOSER_LINE))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, w, cx| {
            w.prevent_default();
            cx.stop_propagation();
        })
        .on_click(on_click_action(
            handler,
            ComposerAction::AcceptPromptSuggestion,
        ))
        .named(strings::COMPOSER_USE_SUGGESTION, true, theme)
        .child(render_suggestion_badge(theme))
        .into_any_element()
}

struct SuggestionOverlay {
    input: AnyElement,
    pill: AnyElement,
    text: SharedString,
}

impl Element for SuggestionOverlay {
    type RequestLayoutState = ();
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.input.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.input.prepaint(window, cx);
        let (left, top) = (design(bounds.left()), design(bounds.top()));
        if !left.is_finite() || !top.is_finite() {
            return false;
        }
        let style = window.text_style();
        let font_size = positive_px(style.font_size.to_pixels(window.rem_size()), 1.0);
        let line_h = chat_px(line_height_px::PORTAL_TYPE_COMPOSER_LINE);
        let ph = sanitize_placeholder(&self.text);
        let text_w = if ph.is_empty() {
            0.0
        } else {
            let run = TextRun {
                len: ph.len(),
                font: style.font(),
                color: style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            design(
                window
                    .text_system()
                    .shape_line(ph, font_size, &[run], None)
                    .width,
            )
        };
        let avail = size(AvailableSpace::MinContent, AvailableSpace::Definite(line_h));
        let pill_sz = self.pill.layout_as_root(avail, window, cx);
        let x = hint_left_px(text_w, design(bounds.size.width), design(pill_sz.width));
        self.pill
            .prepaint_at(point(px(left + x), px(top)), window, cx);
        true
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        pill_ready: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.input.paint(window, cx);
        if *pill_ready {
            self.pill.paint(window, cx);
        }
    }
}

/// Wraps `child` with the inline `Tab` hint when `state` has an active prompt suggestion.
pub(crate) fn wrap_editor_with_suggestion(
    child: AnyElement,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
    bounds: Option<&crate::menus::TriggerBounds>,
) -> AnyElement {
    let Some(text) = state.active_prompt_suggestion() else {
        return child;
    };
    SuggestionOverlay {
        input: child,
        pill: render_suggestion_pill(theme, handler, bounds),
        text: SharedString::from(text.to_owned()),
    }
    .into_any_element()
}

/// Wraps a static empty-composer placeholder with right-edge clipping and the `Tab` hint when offered.
pub(crate) fn wrap_static_placeholder(
    placeholder: String,
    state: &ComposerState,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    if state.active_prompt_suggestion().is_none() {
        return placeholder.into_any_element();
    }
    let clipped = div()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_x_hidden()
        .text_ellipsis()
        .child(placeholder);
    let slot = div()
        .w_full()
        .min_w_0()
        .pr(px(SUGGESTION_HINT_RESERVE_PX))
        .child(clipped)
        .into_any_element();
    wrap_editor_with_suggestion(slot, state, theme, handler, None)
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, Modifiers, Styled};

    use super::*;
    use crate::input_keys::{KeyCommand, resolve_key_command_for};
    use crate::model::{AttachmentChip, DEFAULT_PORTAL_PLACEHOLDER};

    #[test]
    fn hint_left_px_clamps_short_long_narrow_and_non_finite() {
        assert_eq!(hint_left_px(80.0, 300.0, 32.0), 80.0);
        assert_eq!(hint_left_px(290.0, 300.0, 32.0), 260.0);
        assert_eq!(hint_left_px(290.0, 300.0, 56.0), 244.0);
        assert_eq!(hint_left_px(25.0, 30.0, 32.0), 0.0);
        assert_eq!(hint_left_px(f32::NAN, 200.0, 32.0), 0.0);
        assert_eq!(hint_left_px(f32::INFINITY, 200.0, 32.0), 0.0);
        assert_eq!(hint_left_px(50.0, f32::NAN, 32.0), 0.0);
        assert_eq!(hint_left_px(50.0, 200.0, f32::NEG_INFINITY), 50.0);
        assert_eq!(hint_left_px(-12.0, -5.0, -8.0), 0.0);
    }

    #[test]
    fn placeholder_clip_bounds_reserves_only_when_offered() {
        let base = Bounds::new(point(px(10.0), px(20.0)), size(px(200.0), px(22.0)));
        assert_eq!(placeholder_clip_bounds(base, false), base);
        assert_eq!(
            placeholder_clip_bounds(base, true),
            Bounds::new(point(px(10.0), px(20.0)), size(px(160.0), px(22.0)))
        );
        let narrow = Bounds::new(point(px(0.0), px(0.0)), size(px(18.0), px(22.0)));
        assert_eq!(placeholder_clip_bounds(narrow, true).size.width, px(0.0));
        for bad in [f32::NAN, f32::INFINITY, -10.0] {
            let b = Bounds::new(point(px(4.0), px(2.0)), size(px(bad), px(22.0)));
            assert_eq!(placeholder_clip_bounds(b, true).size.width, px(0.0));
        }
    }

    #[test]
    fn badge_uses_theme_tokens_and_i18n_tooltip_copy() {
        assert!(!SUGGESTION_KEYCAP_LABEL.is_empty());
        assert!(!strings::COMPOSER_USE_SUGGESTION.is_empty());
        for theme in [Theme::dark(), Theme::light()] {
            let mut badge = render_suggestion_badge(&theme);
            let style = badge.style();
            assert_eq!(
                style.background,
                Some(theme.keycap_fill().opacity(0.75).into())
            );
            assert_eq!(
                style.border_color,
                Some(theme.border_hairline().opacity(0.80))
            );
            assert_eq!(style.text.color, Some(theme.text_primary().opacity(0.38)));
            assert_eq!(style.text.font_weight, Some(Theme::weight_regular()));
        }
    }

    #[test]
    fn model_suggestion_gating_and_plain_tab_key_resolution() {
        let mut st = ComposerState {
            placeholder: String::new(),
            prompt_suggestion: Some("  Summarize changes  ".into()),
            ..ComposerState::default()
        };
        assert_eq!(st.active_prompt_suggestion(), Some("Summarize changes"));
        assert_eq!(st.effective_placeholder(), "Summarize changes");
        assert!(!st.apply_action(ComposerAction::AcceptPromptSuggestion));
        assert!(!st.apply_action(ComposerAction::DismissPromptSuggestion));

        st.text = " ".into();
        assert_eq!(st.active_prompt_suggestion(), None);
        assert_eq!(st.effective_placeholder(), DEFAULT_PORTAL_PLACEHOLDER);
        st.text.clear();
        st.placeholder = "Custom".into();
        for mutate in [
            |s: &mut ComposerState| s.dragging = true,
            |s: &mut ComposerState| s.busy = true,
            |s: &mut ComposerState| s.voice_active = true,
            |s: &mut ComposerState| s.transcribing = true,
            |s: &mut ComposerState| {
                s.attachments.push(AttachmentChip {
                    id: "1".into(),
                    label: "a.txt".into(),
                    is_image: false,
                    size_bytes: 1,
                    mime: "text/plain".into(),
                });
            },
            |s: &mut ComposerState| s.prompt_suggestion = Some("   ".into()),
        ] {
            let mut copy = st.clone();
            mutate(&mut copy);
            assert_eq!(copy.active_prompt_suggestion(), None);
            assert_eq!(copy.effective_placeholder(), "Custom");
        }

        let tab = |modifiers: Modifiers| Keystroke {
            key: "tab".into(),
            modifiers,
            ..Default::default()
        };
        assert_eq!(
            resolve_key_command_for(&tab(Modifiers::default()), false, false),
            Some(KeyCommand::Tab)
        );
        for modifiers in [
            Modifiers::shift(),
            Modifiers::control(),
            Modifiers::alt(),
            Modifiers {
                platform: true,
                ..Default::default()
            },
            Modifiers {
                function: true,
                ..Default::default()
            },
        ] {
            assert_eq!(resolve_key_command_for(&tab(modifiers), false, false), None);
        }
    }
}
