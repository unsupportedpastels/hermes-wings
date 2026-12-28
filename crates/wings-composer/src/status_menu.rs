//! The three-dot and right-click menus of the status stack, with arrow-key navigation.

use std::rc::Rc;
use wings_ui::scale::px;

use gpui::{
    Anchor, AnyElement, App, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, Pixels, Point, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, anchored, div, point, prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::menu::{
    MENU_VIEWPORT_MARGIN, menu_row_base, menu_section_label, menu_separator, menu_surface,
};
use wings_ui::z_order;

use crate::model::{ActionHandler, ComposerAction, StatusAction};

/// Gap between a menu and the button that opened it.
const MENU_GAP_PX: f32 = 4.0;
const MENU_ICON_PX: f32 = 16.0;

/// One line of a status menu.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuItem {
    Heading(&'static str),
    Separator,
    Action {
        icon: Option<Icon>,
        label: String,
        action: ComposerAction,
        destructive: bool,
        enabled: bool,
    },
}

impl MenuItem {
    fn picks(&self) -> Option<&ComposerAction> {
        match self {
            Self::Action {
                action,
                enabled: true,
                ..
            } => Some(action),
            _ => None,
        }
    }
}

/// Where a menu opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MenuPlace {
    /// Under the button it is mounted in, right edges aligned.
    BelowButton,
    /// Over the button it is mounted in, right edges aligned.
    AboveButton,
    /// At the pointer.
    At(Point<Pixels>),
}

/// The next choosable line from `from` in direction `step`, wrapping around.
pub(crate) fn step_choice(items: &[MenuItem], from: Option<usize>, step: isize) -> Option<usize> {
    let choices: Vec<usize> = (0..items.len())
        .filter(|ix| items[*ix].picks().is_some())
        .collect();
    let count = choices.len() as isize;
    let at = from.and_then(|ix| choices.iter().position(|c| *c == ix));
    let next = match at {
        Some(at) => (at as isize + step).rem_euclid(count),
        None if step < 0 => count - 1,
        None => 0,
    };
    choices.get(usize::try_from(next).ok()?).copied()
}

/// Mounts `items` as an open menu.
pub(crate) fn status_menu(
    items: Vec<MenuItem>,
    place: MenuPlace,
    theme: &Theme,
    handler: &ActionHandler,
) -> AnyElement {
    let (theme, handler) = (*theme, Rc::clone(handler));
    let menu = OpenMenu {
        items: Rc::new(items),
        place,
        theme,
        handler,
    };
    menu.into_any_element()
}

#[derive(IntoElement)]
struct OpenMenu {
    items: Rc<Vec<MenuItem>>,
    place: MenuPlace,
    theme: Theme,
    handler: ActionHandler,
}

fn close(handler: &ActionHandler, window: &mut Window, cx: &mut App) {
    let action = ComposerAction::Status(StatusAction::CloseMenu);
    handler(action, window, cx);
}

impl RenderOnce for OpenMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            items,
            place,
            theme,
            handler,
        } = self;
        // The menu takes the keyboard while it is open and hands it back afterwards.
        let focus = window.use_keyed_state("status-menu-focus", cx, |window, cx| {
            let (focus, before) = (cx.focus_handle(), window.focused(cx));
            window.focus(&focus, cx);
            (focus, before)
        });
        let choice = window.use_keyed_state("status-menu-choice", cx, |_, _| None::<usize>);
        let (focus, before) = focus.read(cx).clone();
        let chosen = *choice.read(cx);
        let hover_bg = theme.floating_hover();

        let rows = items.iter().enumerate().map(|(ix, item)| match item {
            MenuItem::Heading(label) => menu_section_label(label.to_uppercase(), &theme)
                .font_weight(Theme::weight_regular())
                .into_any_element(),
            MenuItem::Separator => menu_separator(&theme).into_any_element(),
            MenuItem::Action {
                icon: kind,
                label,
                action,
                destructive,
                enabled,
            } => {
                let ink = if *destructive {
                    theme.text_danger()
                } else {
                    theme.text_tertiary()
                };
                let (selector, action) = (format!("status-menu-{label}"), action.clone());
                let (handler, before) = (Rc::clone(&handler), before.clone());
                let row = menu_row_base(&theme)
                    .id(SharedString::from(format!("status-menu-row-{ix}")))
                    .debug_selector(move || selector.clone())
                    .role(gpui::accesskit::Role::MenuItem)
                    .aria_label(label.clone())
                    .when(*destructive, |el| el.text_color(theme.text_danger()))
                    .when(chosen == Some(ix), |el| el.bg(hover_bg))
                    .children(kind.map(|kind| icon(kind, MENU_ICON_PX, ink)))
                    .child(div().min_w_0().truncate().child(label.clone()));
                if !enabled {
                    let row = row.opacity(theme.opacity_disabled()).cursor_default();
                    return row.into_any_element();
                }
                row.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        pick(&action, before.as_ref(), &handler, window, cx);
                    })
                    .into_any_element()
            }
        });

        let keys = {
            let (items, handler) = (Rc::clone(&items), Rc::clone(&handler));
            let before = before.clone();
            move |event: &KeyDownEvent, window: &mut Window, cx: &mut App| {
                let step = match event.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    "escape" | "tab" => {
                        cx.stop_propagation();
                        if let Some(before) = &before {
                            window.focus(before, cx);
                        }
                        return close(&handler, window, cx);
                    }
                    "enter" | "space" => {
                        cx.stop_propagation();
                        let action = choice.read(cx).and_then(|ix| items[ix].picks());
                        if let Some(action) = action.cloned() {
                            pick(&action, before.as_ref(), &handler, window, cx);
                        }
                        return;
                    }
                    _ => return,
                };
                cx.stop_propagation();
                choice.update(cx, |choice, cx| {
                    *choice = step_choice(&items, *choice, step);
                    cx.notify();
                });
            }
        };
        let surface = menu_surface(&theme)
            .id("status-menu")
            .debug_selector(|| "status-menu".to_owned())
            .track_focus(&focus)
            .on_key_down(keys)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(rows);

        // Like Desktop, a press outside only closes the menu.
        let shield = {
            let (left, right) = (Rc::clone(&handler), Rc::clone(&handler));
            div()
                .id("status-menu-shield")
                .w(window.viewport_size().width)
                .h(window.viewport_size().height)
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    close(&left, window, cx);
                })
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    close(&right, window, cx);
                })
        };
        let shield = anchored().position(point(px(0.0), px(0.0))).child(shield);
        let menu = match place {
            MenuPlace::BelowButton => anchored()
                .anchor(Anchor::TopRight)
                .offset(point(px(0.0), px(MENU_GAP_PX))),
            MenuPlace::AboveButton => anchored()
                .anchor(Anchor::BottomRight)
                .offset(point(px(0.0), px(-MENU_GAP_PX))),
            MenuPlace::At(at) => anchored().anchor(Anchor::TopLeft).position(at),
        }
        .snap_to_window_with_margin(px(MENU_VIEWPORT_MARGIN))
        .child(div().occlude().child(surface));

        // A zero-size anchor point on the button's corner.
        let above = place == MenuPlace::AboveButton;
        let corner = div().absolute().right_0().size_0();
        z_order::deferred_layer(
            corner
                .when(above, |el| el.top_0())
                .when(!above, |el| el.bottom_0())
                .child(div().child(shield).child(menu)),
            z_order::POPOVER,
        )
    }
}

fn pick(
    action: &ComposerAction,
    before: Option<&gpui::FocusHandle>,
    handler: &ActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(before) = before {
        window.focus(before, cx);
    }
    close(handler, window, cx);
    handler(action.clone(), window, cx);
}
