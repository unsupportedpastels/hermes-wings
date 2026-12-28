//! The chat switcher shown while `Ctrl+Tab` is held (`app/session-switcher.tsx`).

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Deferred, Div, Hsla, InteractiveElement, IntoElement, ParentElement, Role,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder,
};
use wings_i18n::generated::strings;
use wings_protocol::sidebar_model::SessionDotState;
use wings_tokens::generated::{colors, font_size, radius};
use wings_ui::Theme;
use wings_ui::z_order;

/// `HUD_POSITION`: `top-3`.
const TOP_PX: f32 = 12.0;
/// `w-[min(19rem,calc(100vw-2rem))] max-h-[min(22rem,64vh)] p-1`.
const WIDTH_PX: f32 = 304.0;
const MAX_HEIGHT_PX: f32 = 352.0;
const MAX_HEIGHT_RATIO: f32 = 0.64;
const EDGE_PX: f32 = 16.0;
const PAD_PX: f32 = 4.0;
/// `HUD_ITEM`: `gap-2 px-2 py-1`, on the 1rem line of `text-xs`.
const ROW_GAP_PX: f32 = 8.0;
const ROW_PAD_X_PX: f32 = 8.0;
const ROW_PAD_Y_PX: f32 = 4.0;
const ROW_LINE_PX: f32 = 16.0;
/// `text-[0.625rem]` on the slot keys.
const SLOT_TEXT_PX: f32 = 10.0;
const SLOT_SELECTED_OPACITY: f32 = 0.7;
/// `size-1.5`, and `size-1` for a settled chat.
const DOT_PX: f32 = 6.0;
const IDLE_DOT_PX: f32 = 4.0;

/// One chat in the switcher.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherRow {
    pub id: String,
    pub title: String,
    pub dot: SessionDotState,
}

/// What the mouse asks of the switcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitcherAction {
    Pick(String),
    Dismiss,
}

/// Handles a [`SwitcherAction`].
pub type SwitcherHandler = Rc<dyn Fn(SwitcherAction, &mut Window, &mut App)>;

/// Everything the switcher draws.
pub struct SwitcherView<'a> {
    pub rows: &'a [SwitcherRow],
    pub index: usize,
    /// Keys that open the first chats directly, by position.
    pub slot_keys: &'a [Option<String>],
    pub scroll: &'a ScrollHandle,
    pub viewport_height: f32,
}

/// `(fill, outline, size)` of a chat's dot (`session-status-dot.tsx`).
fn dot_look(state: SessionDotState, theme: &Theme) -> (Option<Hsla>, Option<Hsla>, f32) {
    use SessionDotState as S;
    let accent = theme.accent_color("ui-accent", colors::UI_ACCENT);
    match state {
        S::NeedsInput => (Some(theme.color(colors::COLOR_DS_WARNING)), None, DOT_PX),
        S::Working => (Some(accent), None, DOT_PX),
        S::Stalled | S::Delegating => (None, Some(accent), DOT_PX),
        S::Background => (None, Some(theme.text_tertiary()), DOT_PX),
        S::Unread => (Some(theme.color(colors::UI_SUCCESS)), None, DOT_PX),
        S::Draft => (None, Some(theme.text_quaternary()), DOT_PX),
        S::Idle => (Some(theme.text_quaternary()), None, IDLE_DOT_PX),
    }
}

fn dot(state: SessionDotState, theme: &Theme) -> Div {
    let (fill, outline, size) = dot_look(state, theme);
    div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(size))
                .rounded_full()
                .when_some(fill, Styled::bg)
                .when_some(outline, |el, ink| {
                    el.border_1()
                        .when(state == SessionDotState::Delegating, Styled::border_dashed)
                        .border_color(ink)
                }),
        )
}

fn row(
    view: &SwitcherView<'_>,
    at: usize,
    theme: &Theme,
    handler: &SwitcherHandler,
) -> Stateful<Div> {
    let item = &view.rows[at];
    let selected = at == view.index;
    let ink = if selected {
        theme.color(colors::DT_ACCENT_FOREGROUND)
    } else {
        theme.text_secondary()
    };
    let title = match item.title.trim() {
        "" => strings::SIDEBAR_ROW_UNTITLED_PLACEHOLDER,
        title => title,
    };
    let title = SharedString::from(title.to_owned());
    let hover = theme.floating_hover();
    let (id, pick) = (item.id.clone(), Rc::clone(handler));
    div()
        .id(("session-switcher-row", at))
        .debug_selector(move || format!("session-switcher-row-{at}"))
        .role(Role::ListItem)
        .aria_label(title.clone())
        .flex_none()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(px(ROW_GAP_PX))
        .px(px(ROW_PAD_X_PX))
        .py(px(ROW_PAD_Y_PX))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(ROW_LINE_PX))
        .text_color(ink)
        .map(|el| {
            if selected {
                el.bg(theme.color(colors::DT_ACCENT))
            } else {
                el.hover(move |s| s.bg(hover))
            }
        })
        // The press picks: on macOS the held Control turns it into a right press.
        .on_any_mouse_down(move |_, window, cx| {
            cx.stop_propagation();
            window.prevent_default();
            pick(SwitcherAction::Pick(id.clone()), window, cx);
        })
        .child(dot(item.dot, theme))
        .child(div().flex_1().min_w_0().truncate().child(title))
        .when_some(view.slot_keys.get(at).cloned().flatten(), |el, keys| {
            let ink = if selected {
                ink.opacity(SLOT_SELECTED_OPACITY)
            } else {
                theme.text_quaternary()
            };
            el.child(
                div()
                    .flex_none()
                    .font_family(wings_ui::faces::signal())
                    .text_size(px(SLOT_TEXT_PX))
                    .text_color(ink)
                    .child(keys),
            )
        })
}

fn surface(view: &SwitcherView<'_>, theme: &Theme, handler: &SwitcherHandler) -> AnyElement {
    let max_h = (view.viewport_height * MAX_HEIGHT_RATIO).min(MAX_HEIGHT_PX);
    div()
        .id("session-switcher")
        .debug_selector(|| "session-switcher".to_owned())
        .role(Role::List)
        .w_full()
        .max_w(px(WIDTH_PX))
        .max_h(px(max_h))
        .p(px(PAD_PX))
        .overflow_y_scroll()
        .track_scroll(view.scroll)
        .rounded(px(radius::PORTAL_RADIUS_FLOATING))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .shadow(theme.shadow_floating())
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .occlude()
        .children((0..view.rows.len()).map(|at| row(view, at, theme, handler)))
        .into_any_element()
}

/// Draws the switcher over a clear layer that closes it on an outside press.
pub fn render_switcher(
    view: &SwitcherView<'_>,
    theme: &Theme,
    handler: &SwitcherHandler,
) -> [Deferred; 2] {
    let dismiss = Rc::clone(handler);
    let away = div()
        .debug_selector(|| "session-switcher-backdrop".to_owned())
        .absolute()
        .inset_0()
        .occlude()
        .on_any_mouse_down(move |_, window, cx| {
            cx.stop_propagation();
            dismiss(SwitcherAction::Dismiss, window, cx);
        });
    let placed = div()
        .absolute()
        .top(px(TOP_PX))
        .left_0()
        .right_0()
        .px(px(EDGE_PX))
        .flex()
        .justify_center()
        .child(surface(view, theme, handler));
    [
        z_order::deferred_layer(away, z_order::SWITCHER_BACKDROP),
        z_order::deferred_layer(placed, z_order::SWITCHER),
    ]
}
