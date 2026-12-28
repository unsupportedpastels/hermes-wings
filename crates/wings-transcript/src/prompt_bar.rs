//! What hovering a prompt shows beside its bubble: when it was sent, Reply, then Stop or Restore
//! (`user-message.tsx:285-380`, `redesign.css:735`), then Edit, Copy and, where offered, the pin.
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ParentElement, Pixels, Position,
    SharedString, Style, Styled, Window, div, point, relative, size,
};
use wings_i18n::generated::strings;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton, RevealLayout, RevealPrepaint};
use wings_ui::scale::px;

use crate::message_actions::{
    ACTION_BUTTON_ICON_PX, bar_reply, build_hover_timestamp_node, edit_action_for,
    effective_timestamp_ms, reply_action_for, user_copy_action, user_message_group_name,
};
use crate::model::{
    ActionHandler, ReplyToAuthor, TranscriptAction, TranscriptMessage, on_click_action,
};
use crate::turn_facts::PromptControl;

/// Between the controls and the bubble (`calc(100% + 0.25rem)`), and between two controls.
const GAP_PX: f32 = 4.0;
/// Height of the controls (`2rem`), level with the bubble's lower edge.
const HEIGHT_PX: f32 = 32.0;
/// `size-6`, and `size-5` for Stop.
const BUTTON_PX: f32 = 24.0;
const STOP_PX: f32 = 20.0;

fn button_plate(_id: &ElementId, glyph: Icon, edge: f32, theme: &Theme) -> Div {
    let group = SharedString::new_static("transcript-prompt-btn");
    let (rest, ink) = (theme.text_secondary(), theme.text_primary());
    let fill = theme.token_color(
        "ui-control-active-background",
        colors::UI_CONTROL_ACTIVE_BACKGROUND,
    );
    let face = icon(glyph, ACTION_BUTTON_ICON_PX, rest);
    div()
        .group(group.clone())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(edge))
        .rounded(px(radius::RADIUS_MD))
        .cursor_pointer()
        .hover(move |s| s.bg(fill))
        .child(face.group_hover(group, move |s| s.text_color(ink)))
}

fn button(
    id: String,
    (glyph, edge): (Icon, f32),
    label: &'static str,
    action: TranscriptAction,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealButton {
    let id = ElementId::Name(id.into());
    let face_id = id.clone();
    let theme = *theme;
    let click = on_click_action(handler, action);
    RevealButton::lazy(
        id,
        label,
        move || button_plate(&face_id, glyph, edge, &theme),
        click,
    )
    .tooltip(label)
    .radius(radius::RADIUS_MD)
}

/// The controls of prompt `msg`.
pub(crate) fn render_prompt_actions(
    prefix: &str,
    msg: &TranscriptMessage,
    theme: &Theme,
    handler: &ActionHandler,
) -> RevealBar {
    let (target, content) = (msg.id.as_str(), msg.content.as_str());
    let layout = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(GAP_PX))
        .h(px(HEIGHT_PX))
        .debug_selector(|| "aui_user-msg-actions".to_owned());
    let id = SharedString::from(format!("{prefix}-user-actions"));
    let mut row =
        RevealBar::new(id, user_message_group_name(prefix), layout, theme).skip_when_hidden();
    if let Some(time) = msg
        .timestamp
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (text, ms, tip_id, theme) = (
            time.to_owned(),
            effective_timestamp_ms(msg),
            format!("{prefix}-user-hover-time"),
            *theme,
        );
        row = row.lazy_child(move || build_hover_timestamp_node(tip_id, &text, ms, &theme));
    }
    if let Some(action) = reply_action_for(ReplyToAuthor::User, target, content) {
        let id = format!("{prefix}-user-reply");
        row = row.button(bar_reply(id, action, theme, handler));
    }
    let add =
        |row: RevealBar, name: &str, face: (Icon, f32), label, act, tip: Option<&'static str>| {
            let id = format!("{prefix}-user-{name}");
            let button = button(id, face, label, act, theme, handler);
            row.button(match tip {
                Some(tip) => button.tooltip(tip),
                None => button,
            })
        };
    match msg.facts.control {
        PromptControl::Stop => {
            let (label, act) = (strings::ASSISTANT_THREAD_STOP, TranscriptAction::StopTurn);
            row = add(row, "stop", (Icon::StopSolid, STOP_PX), label, act, None);
        }
        PromptControl::Restore => {
            let label = strings::ASSISTANT_THREAD_RESTORE_CHECKPOINT;
            let act = TranscriptAction::RestorePrompt(msg.id.clone());
            let tip = Some(strings::ASSISTANT_THREAD_RESTORE_FROM_HERE);
            row = add(row, "restore", (Icon::Undo, BUTTON_PX), label, act, tip);
        }
        PromptControl::None => {}
    }
    if let Some(act) = edit_action_for(target, content) {
        let label = strings::ASSISTANT_THREAD_EDIT_MESSAGE;
        row = add(row, "edit", (Icon::Pencil, BUTTON_PX), label, act, None);
    }
    if !content.trim().is_empty() {
        let (label, act) = (strings::ASSISTANT_THREAD_COPY, user_copy_action(content));
        row = add(row, "copy", (Icon::Copy, BUTTON_PX), label, act, None);
    }
    if msg.facts.offer_pin {
        let label = if msg.facts.unpinned {
            strings::ASSISTANT_THREAD_PIN_PROMPTS
        } else {
            strings::ASSISTANT_THREAD_UNPIN_PROMPTS
        };
        let act = TranscriptAction::TogglePromptPin;
        row = row.button(button(
            format!("{prefix}-user-pin"),
            (Icon::Pin, BUTTON_PX),
            label,
            act,
            theme,
            handler,
        ));
    }
    row
}

/// Where controls of `width` go for a bubble: its left, or under it when a wide bubble in a narrow
/// chat leaves no room there. Main lets them slide out of view then.
fn place(bubble: Bounds<Pixels>, width: Pixels, left_edge: Pixels) -> gpui::Point<Pixels> {
    let beside = bubble.left() - px(GAP_PX) - width;
    if beside >= left_edge && bubble.size.height > px(1.0) {
        point(beside, bubble.bottom() - px(HEIGHT_PX))
    } else {
        point(bubble.left(), bubble.bottom())
    }
}

/// Draws the controls next to the element it is put in, which must be `relative()`. It takes no
/// room, so showing them never moves the chat.
pub(crate) struct Beside(Option<RevealBar>);

pub(crate) enum BesideLayout {
    Hidden(RevealLayout),
    Floating,
}

pub(crate) enum BesidePrepaint {
    Hidden(RevealPrepaint),
    Floating(AnyElement),
    Empty,
}

impl Beside {
    pub(crate) fn new(bar: RevealBar) -> Self {
        Self(Some(bar))
    }
}

pub(crate) fn beside_style() -> Style {
    let mut style = Style {
        position: Position::Absolute,
        ..Style::default()
    };
    style.inset.left = px(0.0).into();
    style.inset.top = px(0.0).into();
    style.size.width = relative(1.0).into();
    style.size.height = relative(1.0).into();
    style
}

impl Element for Beside {
    type RequestLayoutState = BesideLayout;
    type PrepaintState = BesidePrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, BesideLayout) {
        let style = beside_style();
        if let Some(bar) = self.0.as_mut()
            && !bar.is_active(window, cx)
        {
            let (child, layout) = bar.request_layout(None, None, window, cx);
            return (
                window.request_layout(style, [child], cx),
                BesideLayout::Hidden(layout),
            );
        }
        (window.request_layout(style, [], cx), BesideLayout::Floating)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut BesideLayout,
        window: &mut Window,
        cx: &mut App,
    ) -> BesidePrepaint {
        match layout {
            BesideLayout::Hidden(inner) => match self.0.as_mut() {
                Some(bar) => {
                    BesidePrepaint::Hidden(bar.prepaint(None, None, bounds, inner, window, cx))
                }
                None => BesidePrepaint::Empty,
            },
            BesideLayout::Floating => {
                let Some(bar) = self.0.take() else {
                    return BesidePrepaint::Empty;
                };
                let mut el = bar.into_any_element();
                let free = size(AvailableSpace::MinContent, AvailableSpace::MinContent);
                let extent = el.layout_as_root(free, window, cx);
                let at = place(bounds, extent.width, window.content_mask().bounds.left());
                el.prepaint_at(at, window, cx);
                BesidePrepaint::Floating(el)
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut BesideLayout,
        state: &mut BesidePrepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        match (layout, state) {
            (BesideLayout::Hidden(inner), BesidePrepaint::Hidden(prepaint)) => {
                if let Some(bar) = self.0.as_mut() {
                    bar.paint(None, None, bounds, inner, prepaint, window, cx);
                }
            }
            (_, BesidePrepaint::Floating(el)) => el.paint(window, cx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_sit_beside_the_bubble_and_under_it_without_room() {
        let bubble = |x: f32, h: f32| Bounds::new(point(px(x), px(50.0)), size(px(400.0), px(h)));
        let at = |b| place(b, px(150.0), px(100.0));
        assert_eq!(at(bubble(254.0, 34.0)), point(px(100.0), px(52.0)));
        assert_eq!(at(bubble(253.0, 34.0)), point(px(253.0), px(84.0)));
        // A picture without words has no bubble to stand beside.
        assert_eq!(at(bubble(500.0, 0.0)), point(px(500.0), px(50.0)));
    }
}
