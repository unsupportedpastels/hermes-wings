//! The pile of toasts in the corner (`components/notifications.tsx`, `ui/card-stack.tsx`): one card
//! in front, the rest behind "Show 2 more notifications" and "Clear all".

use std::collections::HashMap;
use std::time::{Duration, Instant};
use wings_ui::scale::{design, px};

use gpui::{
    Animation, AnimationExt, App, Deferred, Div, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, RenderOnce,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, accesskit::Role, canvas,
    div, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use crate::model::{ShellAction, ShellActionHandler, ShellState, ToastItem, ToastTone};
use crate::overlays::{TOAST_REGION_PADDING, TOAST_REGION_WIDTH, place_toasts, render_toast_row};

/// How long a card without a time of its own stays (`store/notifications.ts`, `defaultDuration`).
const LIFE: Duration = Duration::from_secs(5);
/// `CardStack`: the next card peeks out this far, and a card arrives in this time.
const PEEK: f32 = 7.0;
const PEEK_INSET: f32 = TOAST_REGION_WIDTH * 0.02;
const ARRIVE: Duration = Duration::from_millis(220);
const EXPANDED_MAX_HEIGHT: f32 = 0.7;
const DETAIL_MAX_HEIGHT: f32 = 128.0;

/// How the pile shows and which card is in front.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastDeck {
    pub expanded: bool,
    pub hovered: bool,
    /// An approval, password or permission question is on screen: nothing may lie over it.
    pub covered: bool,
    front: Option<String>,
    /// Counts up whenever a toast is shown again, so that its time starts over.
    shown: HashMap<String, u64>,
    count: u64,
}

/// More urgent first.
fn rank(tone: ToastTone) -> u8 {
    match tone {
        ToastTone::Danger => 2,
        ToastTone::Warning => 1,
        ToastTone::Neutral | ToastTone::Success => 0,
    }
}

impl ToastItem {
    /// How long the toast stays by itself. `None` means until it is closed.
    pub fn life(&self) -> Option<Duration> {
        (rank(self.tone) == 0 && !self.stays).then_some(LIFE)
    }
}

impl ToastDeck {
    /// Nothing times out while it is being read or cannot be seen.
    pub fn is_held(&self) -> bool {
        self.hovered || self.covered
    }

    /// Changes whenever toast `id` is shown again.
    pub fn showing(&self, id: &str) -> u64 {
        self.shown.get(id).copied().unwrap_or_default()
    }

    pub(crate) fn pushed(&mut self, id: &str, toasts: &[ToastItem]) {
        self.count += 1;
        self.shown.insert(id.to_owned(), self.count);
        self.settle(toasts);
        let of = |id: &str| toasts.iter().find(|t| t.id == id).map(|t| rank(t.tone));
        // A hovered card stays in front; otherwise a newer toast of equal or higher urgency wins.
        if !self.hovered && of(id) >= self.front.as_deref().and_then(of) {
            self.front = Some(id.to_owned());
        }
    }

    pub(crate) fn settle(&mut self, toasts: &[ToastItem]) {
        self.shown
            .retain(|id, _| toasts.iter().any(|t| t.id == *id));
        if toasts.len() < 2 {
            self.expanded = false;
        }
        if toasts.is_empty() {
            self.hovered = false;
        }
        let gone = |id: &String| !toasts.iter().any(|t| t.id == *id);
        if self.front.as_ref().is_none_or(gone) {
            self.front = by_urgency(toasts).first().map(|t| t.id.clone());
        }
    }
}

/// Most urgent first, then newest.
fn by_urgency(toasts: &[ToastItem]) -> Vec<&ToastItem> {
    let mut order: Vec<&ToastItem> = toasts.iter().rev().collect();
    order.sort_by_key(|t| std::cmp::Reverse(rank(t.tone)));
    order
}

impl ShellState {
    /// Whether a web page has to make room, since it always lies above the toasts. Standing notices
    /// wait until the page is left.
    pub fn toasts_need_room(&self) -> bool {
        self.toast_order().iter().any(|t| !t.stays)
    }

    /// The toasts that may be drawn now, front card first.
    pub fn toast_order(&self) -> Vec<&ToastItem> {
        let mut order = by_urgency(&self.toasts);
        if self.toast_deck.covered {
            order.retain(|t| t.about_question);
        }
        if let Some(at) = order
            .iter()
            .position(|t| Some(&t.id) == self.toast_deck.front.as_ref())
            && !self.toast_deck.expanded
        {
            order[..=at].rotate_right(1);
        }
        order
    }
}

/// Where a drag started and how far the card has followed it.
#[derive(Default)]
struct Swipe {
    from: Option<Point<Pixels>>,
    by: f32,
    moved: bool,
    last: Option<(f32, Instant)>,
    /// Pixels per millisecond.
    speed: f32,
}

impl Swipe {
    fn follow(&mut self, at: Point<Pixels>, now: Instant) {
        let Some(from) = self.from else {
            return;
        };
        let (x, y) = (design(at.x - from.x), design(at.y - from.y));
        if !self.moved {
            if y.abs() > x.abs() && y.abs() > 6.0 {
                *self = Self::default();
                return;
            }
            if x.abs() < 6.0 {
                return;
            }
            self.moved = true;
        }
        if let Some((before, then)) = self.last {
            let ms = now.duration_since(then).as_secs_f32() * 1_000.0;
            self.speed = (x - before) / ms.max(1.0);
        }
        (self.by, self.last) = (x, Some((x, now)));
    }

    /// Whether letting go here throws the card away (`card-stack.tsx`, `onPointerUp`).
    fn throws(&self, now: Instant) -> bool {
        let far = self.by.abs() > (TOAST_REGION_WIDTH * 0.22).min(96.0);
        let recent = |(_, then): (f32, Instant)| now.duration_since(then).as_millis() < 80;
        let fast = self.last.is_some_and(recent) && self.speed.abs() > 0.5 && self.by.abs() > 18.0;
        self.moved && (far || fast)
    }
}

#[derive(IntoElement)]
struct Card {
    toast: ToastItem,
    showing: u64,
    index: usize,
    theme: Theme,
    on_action: ShellActionHandler,
}

impl RenderOnce for Card {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (id, handler) = (self.toast.id.clone(), self.on_action.clone());
        let key = SharedString::from(format!("portal-toast-swipe-{id}"));
        let swipe = window.use_keyed_state(key.clone(), cx, |_, _| Swipe::default());
        let (by, dragging) = {
            let now = swipe.read(cx);
            (now.by, now.from.is_some())
        };
        let press = swipe.clone();
        let row = render_toast_row(self.index, &self.toast, &self.theme, &self.on_action)
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                press.update(cx, |swipe, cx| {
                    *swipe = Swipe {
                        from: Some(event.position),
                        ..Swipe::default()
                    };
                    cx.notify();
                });
            })
            .map(|row| {
                if by == 0.0 {
                    row.cursor_grab()
                } else {
                    row.cursor_grabbing()
                }
            });
        let track = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let moving = swipe.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase.capture() {
                        moving.update(cx, |swipe, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                swipe.follow(event.position, Instant::now());
                            } else {
                                *swipe = Swipe::default();
                            }
                            cx.notify();
                        });
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase.capture() {
                        let done = swipe.update(cx, |swipe, cx| {
                            cx.notify();
                            std::mem::take(swipe).throws(Instant::now())
                        });
                        if done {
                            handler(ShellAction::DismissToast(id.clone()), window, cx);
                        }
                    }
                });
            },
        );
        let role = if self.toast.tone == ToastTone::Danger {
            Role::Alert
        } else {
            Role::Status
        };
        let label = match &self.toast.message {
            Some(message) => format!("{}. {message}", self.toast.title),
            None => self.toast.title.clone(),
        };
        let card = div()
            .id(key)
            .role(role)
            .aria_label(label)
            .relative()
            .left(px(by))
            .w_full()
            .child(row)
            .when(dragging, |el| el.child(track.size_0()));
        if cx.reduce_motion() {
            return card.into_any_element();
        }
        let arrive = Animation::new(ARRIVE).with_easing(gpui::ease_out_quint());
        let once = SharedString::from(format!("portal-toast-arrive-{}", self.showing));
        card.with_animation(once, arrive, |card, t| {
            card.opacity(0.6 + 0.4 * t).mt(px(PEEK * (t - 1.0)))
        })
        .into_any_element()
    }
}

/// A small text button that a screen reader can find.
fn text_button(
    id: impl Into<SharedString>,
    label: String,
    action: ShellAction,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let (id, handler, hover) = (id.into(), on_action.clone(), theme.text_primary());
    let selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .role(Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .flex_none()
        .px(px(6.0))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .text_color(theme.text_muted())
        .hover(move |s| s.text_color(hover))
        .focus_visible(move |s| s.text_color(hover).underline())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            handler(action.clone(), window, cx);
        })
        .child(label)
}

/// "Details" with the full text and a button that copies it.
pub(crate) fn render_toast_detail(
    toast: &ToastItem,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Div> {
    let detail = toast.detail.as_ref()?;
    let id = &toast.id;
    let fold = text_button(
        format!("portal-toast-details-{id}"),
        s::NOTIFICATIONS_DETAILS.to_owned(),
        ShellAction::ToggleToastDetail(id.clone()),
        theme,
        on_action,
    );
    let copy = if detail.copied {
        s::COMMON_COPIED
    } else {
        s::NOTIFICATIONS_COPY_DETAIL
    };
    let base = div()
        .mt(px(8.0))
        .flex()
        .flex_col()
        .items_start()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(fold.aria_expanded(detail.open).ml(px(-6.0)));
    Some(base.when(detail.open, |el| {
        let text = div()
            .id(SharedString::from(format!("portal-toast-detail-text-{id}")))
            .w_full()
            .max_h(px(DETAIL_MAX_HEIGHT))
            .overflow_y_scroll()
            .font_family(FONT_MONO)
            .text_size(px(11.0))
            .text_color(theme.text_muted())
            .child(detail.text.clone());
        el.child(
            div()
                .mt(px(4.0))
                .w_full()
                .p(px(8.0))
                .rounded(px(radius::PORTAL_RADIUS_CONTROL))
                .bg(theme.canvas())
                .child(text)
                .child(div().mt(px(4.0)).flex().child(text_button(
                    format!("portal-toast-copy-{id}"),
                    copy.to_owned(),
                    ShellAction::CopyToastDetail(id.clone()),
                    theme,
                    on_action,
                ))),
        )
    }))
}

fn controls(more: usize, expanded: bool, theme: &Theme, on_action: &ShellActionHandler) -> Div {
    let verb = if expanded {
        s::NOTIFICATIONS_HIDE
    } else {
        s::NOTIFICATIONS_SHOW
    };
    let show = format!("{verb} {}", wings_i18n::format_more_notifications(more));
    let button =
        |id: &'static str, label: String, action| text_button(id, label, action, theme, on_action);
    div()
        .w_full()
        .min_h(px(28.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .bg(theme.elevated())
        .border_1()
        .border_color(theme.border_floating())
        .rounded(px(radius::PORTAL_RADIUS_CARD))
        .shadow(theme.shadow_floating())
        .occlude()
        .child(button("portal-toast-show", show, ShellAction::ToggleToasts).aria_expanded(expanded))
        .child(button(
            "portal-toast-clear",
            s::NOTIFICATIONS_CLEAR_ALL.to_owned(),
            ShellAction::ClearToasts,
        ))
}

/// The edge of the next card behind the front one.
fn peek(theme: &Theme) -> Div {
    div()
        .mx(px(PEEK_INSET))
        .h(px(PEEK))
        .bg(theme.elevated())
        .border_t_1()
        .border_l_1()
        .border_r_1()
        .border_color(theme.border_floating())
        .rounded_t(px(radius::PORTAL_RADIUS_FLOATING))
        .opacity(0.6)
}

/// The whole pile, in the window's end corner.
pub(crate) fn render_toast_deck(
    state: &ShellState,
    insets: impl FnOnce(f32) -> (f32, f32) + 'static,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Option<Deferred> {
    let order = state.toast_order();
    let more = order.len().checked_sub(1)?;
    let expanded = state.toast_deck.expanded && more > 0;
    let shown = if expanded { &order[..] } else { &order[..1] };
    let cards = shown.iter().enumerate().map(|(index, toast)| Card {
        toast: (*toast).clone(),
        showing: state.toast_deck.showing(&toast.id),
        index,
        theme: *theme,
        on_action: on_action.clone(),
    });
    let deck = div().debug_selector(|| "portal-toast-stack".to_owned());
    let deck = deck.w_full().flex().flex_col();
    let deck = deck
        .when(expanded, |el| el.gap(px(8.0)))
        .when(!expanded && more > 0, |el| el.child(peek(theme)))
        .children(cards);
    let hover = on_action.clone();
    let region = div()
        .id("portal-toast-region")
        .role(Role::Group)
        .aria_label(s::NOTIFICATIONS_REGION)
        .w_full()
        .p(px(TOAST_REGION_PADDING))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_hover(move |over, window, cx| hover(ShellAction::HoverToasts(*over), window, cx))
        .child(deck)
        .when(more > 0, |el| {
            el.child(controls(more, expanded, theme, on_action))
        });
    let scrolls = expanded;
    let at_top = state.toast_deck.covered;
    Some(place_toasts(insets, at_top, move |room| {
        let most = px(room * EXPANDED_MAX_HEIGHT);
        // Without a limit nothing is clipped, the shadow included.
        let region = region.when(scrolls, |el| el.max_h(most).overflow_y_scroll());
        region.into_any_element()
    }))
}

#[cfg(test)]
#[path = "toast_deck_tests.rs"]
mod tests;
