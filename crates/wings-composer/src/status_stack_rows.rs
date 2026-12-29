//! One row of the status stack: Desktop's four columns (close button, state icon, text, actions)
//! from `components/chat/status-row.tsx` and `components/chat/status-stack.css`.

use gpui::{
    AnyElement, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{line_height_px as lh, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::reveal::{RevealBar, RevealButton};
use wings_ui::scale::px;

use super::{SECTION_ICON_OPACITY, SECTION_LABEL_OPACITY, row_flex};
use crate::menus::model_picker::stop_mouse_down;
use crate::model::{ActionHandler, ComposerAction, on_click_action};
use crate::status_stack_subagents::{BrailleSpinnerKind, braille_spinner};

/// Width of the close-button column (`--status-action-width`).
pub(crate) const ROW_ACTION_COL_PX: f32 = 12.0;
/// Width of the state-icon column (`--status-icon-width`).
pub(crate) const ROW_ICON_COL_PX: f32 = 12.8;
/// Space between columns (`--status-gap`).
pub(crate) const ROW_GAP_PX: f32 = 6.0;
/// Left inset of a row outside a section, before nesting.
pub(crate) const ROW_INSET_LEFT_PX: f32 = 8.0;
/// Right inset of every row.
pub(crate) const ROW_INSET_RIGHT_PX: f32 = 10.0;
/// Extra inset inside a section and per nesting level (`--status-nest`).
pub(crate) const ROW_NEST_PX: f32 = 4.0;
/// Deepest nesting level that still indents.
const ROW_MAX_DEPTH: usize = 4;
/// Row text (`text-[0.73rem] leading-4`).
pub(crate) const ROW_TEXT_PX: f32 = 11.68;
/// Supporting text of a goal, loop or heartbeat (`text-[0.7rem]`).
pub(crate) const ROW_NOTE_PX: f32 = 11.2;
/// Small text after a row's label (`text-[0.62rem]`).
pub(crate) const ROW_META_PX: f32 = 9.92;
/// Exit code badge (`text-[0.58rem]`).
const ROW_BADGE_PX: f32 = 9.28;
/// One line of row text.
pub(crate) const ROW_LINE_PX: f32 = lh::PORTAL_BREADCRUMB_LINE;
/// Icons in rows and section headers (`0.8rem`).
pub(crate) const ROW_ICON_PX: f32 = 12.8;
/// Spinner glyph (`text-[0.85rem]`).
const ROW_SPINNER_PX: f32 = 13.6;
const DISMISS_BTN_PX: f32 = 16.0;
const RING_ALPHA: f32 = 0.60;
const ROW_GROUP: &str = "status-row";

/// What a row's text looks like.
#[derive(Clone, Copy)]
pub(crate) struct RowText {
    pub(crate) size: f32,
    pub(crate) color: Hsla,
}

impl RowText {
    /// Ordinary row text (`text-foreground/92`).
    pub(crate) fn normal(theme: &Theme) -> Self {
        Self {
            size: ROW_TEXT_PX,
            color: theme.text_primary().opacity(SECTION_LABEL_OPACITY),
        }
    }

    /// The same size in another color.
    pub(crate) fn tinted(color: Hsla) -> Self {
        Self {
            size: ROW_TEXT_PX,
            color,
        }
    }
}

/// A button of a row or section header; `Off` cannot be pressed or focused.
pub(crate) enum BarButton {
    Live(Box<RevealButton>),
    Off(AnyElement),
}

/// Lays `buttons` out in a line. With `hidden_in` they stay out of sight until that hover group is
/// hovered or one of them has keyboard focus.
pub(crate) fn button_bar(
    id: impl Into<ElementId>,
    buttons: Vec<BarButton>,
    hidden_in: Option<&'static str>,
    theme: &Theme,
) -> RevealBar {
    let layout = row_flex().flex_none().gap(px(2.0));
    let mut bar = RevealBar::new(id, hidden_in.unwrap_or_default(), layout, theme).inset_ring();
    if hidden_in.is_none() {
        bar = bar.always_shown();
    }
    buttons.into_iter().fold(bar, |bar, button| match button {
        BarButton::Live(button) => bar.button(*button),
        BarButton::Off(face) => bar.child(face),
    })
}

/// Everything a row shows besides its text element.
pub(crate) struct Row {
    pub(crate) id: SharedString,
    pub(crate) in_section: bool,
    pub(crate) depth: usize,
    pub(crate) dismiss: Option<AnyElement>,
    pub(crate) leading: Option<AnyElement>,
    actions: Option<(Vec<BarButton>, bool)>,
    /// Gives the buttons their full height instead of tucking them 2px into the padding.
    pub(crate) tall_actions: bool,
}

impl Row {
    /// A row inside a section.
    pub(crate) fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            in_section: true,
            depth: 0,
            dismiss: None,
            leading: None,
            actions: None,
            tall_actions: false,
        }
    }

    pub(crate) fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// Buttons at the right end, shown on hover and focus unless `always_shown`.
    pub(crate) fn actions(mut self, buttons: Vec<BarButton>, always_shown: bool) -> Self {
        self.actions = (!buttons.is_empty()).then_some((buttons, always_shown));
        self
    }

    fn inset_left(&self) -> f32 {
        let levels = self.depth.min(ROW_MAX_DEPTH) + usize::from(self.in_section);
        ROW_INSET_LEFT_PX + levels as f32 * ROW_NEST_PX
    }

    /// Builds the row around `content`, which fills the text column.
    pub(crate) fn build(self, content: impl IntoElement, theme: &Theme) -> Stateful<Div> {
        let hover = theme.row_hover();
        let inset = self.inset_left();
        let slot = |width: f32, child: Option<AnyElement>| {
            row_flex()
                .flex_none()
                .justify_center()
                .w(px(width))
                .h(px(ROW_LINE_PX))
                .children(child)
        };
        let bar_id = ElementId::from((ElementId::from(self.id.clone()), "actions"));
        let actions = self.actions.map(|(buttons, always_shown)| {
            let bar = button_bar(bar_id, buttons, (!always_shown).then_some(ROW_GROUP), theme);
            bar.when(!self.tall_actions, |bar| bar.mt(px(-2.0)))
        });
        div()
            .id(self.id)
            .group(ROW_GROUP)
            .flex()
            .items_start()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(px(ROW_GAP_PX))
            .pl(px(inset))
            .pr(px(ROW_INSET_RIGHT_PX))
            .py(px(4.0))
            .hover(move |s| s.bg(hover))
            .debug_selector(|| "status-row".to_owned())
            .child(slot(ROW_ACTION_COL_PX, self.dismiss))
            .child(slot(ROW_ICON_COL_PX, self.leading))
            .child(content)
            .children(actions)
    }
}

/// The text column holding one cut-off line, with `tail` after it.
pub(crate) fn row_line(label: String, text: RowText, tail: Option<Div>) -> Div {
    let label = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .debug_selector(|| "status-row-text".to_owned())
        .child(wings_ui::one_line(label));
    text_column(text)
        .flex()
        .gap(px(8.0))
        .child(label)
        .children(tail)
}

/// The empty text column with its type set.
pub(crate) fn text_column(text: RowText) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .text_size(px(text.size))
        .line_height(px(ROW_LINE_PX))
        .text_color(text.color)
}

/// The red exit-code badge of a failed background job.
pub(crate) fn badge_el(text: String, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(4.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .bg(theme.badge_error_fill())
        .text_color(theme.badge_error_ink())
        .text_size(px(ROW_BADGE_PX))
        .line_height(px(ROW_LINE_PX))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A state icon.
pub(crate) fn glyph_el(kind: Icon, color: Hsla) -> AnyElement {
    icon(kind, ROW_ICON_PX, color).into_any_element()
}

/// The running spinner.
pub(crate) fn row_spinner(color: Hsla) -> AnyElement {
    sized_spinner(ROW_SPINNER_PX, color)
}

/// The running spinner at a specific font size (e.g. `0.8rem` in the Simple tasks line).
pub(crate) fn sized_spinner(size_px: f32, color: Hsla) -> AnyElement {
    let kind = BrailleSpinnerKind::Braille;
    braille_spinner("status-row-spinner", kind, size_px, color).into_any_element()
}

/// The dashed ring of an unfinished task or criterion.
pub(crate) fn pending_ring(theme: &Theme) -> AnyElement {
    div()
        .size(px(ROW_NOTE_PX))
        .rounded_full()
        .border_1()
        .border_dashed()
        .border_color(theme.text_muted().opacity(RING_ALPHA))
        .into_any_element()
}

/// Makes `button` reachable with Tab and gives it the focus ring.
pub(crate) fn keyboard_stop(button: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
    let ring = theme.focus_ring();
    button
        .tab_index(0)
        .border_1()
        .border_color(theme.transparent())
        .focus_visible(move |s| s.border_color(ring))
}

/// The `16x16` close button in a row's first column (`status-dismiss-button.tsx`).
pub(crate) fn dismiss_button(
    elem_id: String,
    tip: &'static str,
    selector: &'static str,
    action: Option<ComposerAction>,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let bar_id = SharedString::from(format!("{elem_id}-bar"));
    let spec = ActionButton {
        id: SharedString::from(elem_id),
        icon: Icon::Close,
        tip: SharedString::new_static(tip),
        selector,
        action,
        label: None,
        size: DISMISS_BTN_PX,
        destructive: false,
    };
    let button = action_button(spec, theme, handler);
    button_bar(bar_id, vec![button], None, theme).into_any_element()
}

/// How an icon button in a row or section header looks and what it does.
pub(crate) struct ActionButton {
    pub(crate) id: SharedString,
    pub(crate) icon: Icon,
    pub(crate) tip: SharedString,
    pub(crate) selector: &'static str,
    /// `None` draws the button disabled.
    pub(crate) action: Option<ComposerAction>,
    /// Text after the icon.
    pub(crate) label: Option<String>,
    pub(crate) size: f32,
    pub(crate) destructive: bool,
}

/// Builds an icon button for a [`button_bar`].
pub(crate) fn action_button(
    spec: ActionButton,
    theme: &Theme,
    handler: &ActionHandler,
) -> BarButton {
    let selector = spec.selector;
    let rest = theme.text_muted().opacity(SECTION_ICON_OPACITY);
    let hover_bg = theme.control_hover();
    let hover_ink = if spec.destructive {
        theme.text_danger()
    } else {
        theme.text_primary()
    };
    let labelled = spec.label.is_some();
    let face = row_flex()
        .flex_none()
        .justify_center()
        .h(px(spec.size))
        .when(!labelled, |el| el.w(px(spec.size)))
        .when(labelled, |el| el.px(px(6.0)).gap(px(4.0)))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(ROW_NOTE_PX))
        .line_height(px(ROW_LINE_PX))
        .text_color(rest)
        .debug_selector(move || selector.to_owned())
        .child(icon(spec.icon, ROW_ICON_PX, rest))
        .children(spec.label);
    let Some(action) = spec.action else {
        let face = face.opacity(theme.opacity_disabled()).cursor_default();
        return BarButton::Off(face.into_any_element());
    };
    let face = face
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(hover_ink));
    let press = on_click_action(handler, action);
    let button = RevealButton::new(spec.id, spec.tip.clone(), face, press).tooltip(spec.tip);
    BarButton::Live(Box::new(button))
}

/// Type and spacing of a small text button.
#[derive(Clone, Copy)]
pub(crate) struct LinkStyle {
    pub(crate) size: f32,
    pub(crate) inset: f32,
    pub(crate) weight: FontWeight,
    pub(crate) ink: Hsla,
    pub(crate) hover_ink: Hsla,
}

impl LinkStyle {
    pub(crate) fn new(size: f32, inset: f32, weight: FontWeight, theme: &Theme) -> Self {
        Self {
            size,
            inset,
            weight,
            ink: theme.text_muted().opacity(super::ROW_MUTED_ALPHA),
            hover_ink: theme.text_primary(),
        }
    }
}

/// A small text button (`variant="text"`).
pub(crate) fn text_button(
    id: &'static str,
    label: &'static str,
    style: LinkStyle,
    action: Option<ComposerAction>,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let hover_ink = style.hover_ink;
    let button = div()
        .id(id)
        .flex_none()
        // The focus ring's border must not move the text.
        .px(px(style.inset))
        .m(px(-1.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(style.size))
        .font_weight(style.weight)
        .line_height(px(ROW_LINE_PX))
        .text_color(style.ink)
        .on_mouse_down(MouseButton::Left, stop_mouse_down)
        .debug_selector(move || id.to_owned())
        .child(label);
    let Some(action) = action else {
        let button = button.opacity(theme.opacity_disabled()).cursor_default();
        return button.into_any_element();
    };
    keyboard_stop(button, theme)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_ink))
        .on_click(on_click_action(handler, action))
        .into_any_element()
}
