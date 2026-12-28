//! The scrolling row of chat tabs (`pane-tab.tsx`, `tree-group.tsx`, `portal-shell.css`).
//!
//! Every tab stays in the strip. A long strip scrolls by wheel or by the buttons at its ends, and
//! follows the tab in front.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};
use wings_ui::scale::{design, px};

use super::tab_mark::{TabMarkKind, build_new_tab_button, render_tab_mark, resolve_tab_mark};
use super::{tab_aux_click_action, tab_is_closeable, title_track};
use crate::model::{ShellAction, ShellActionHandler, TabItem};
use crate::nav_rail::text_tooltip;
use crate::tab_drag::{self, Load};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, ClickEvent, ContentMask, CursorStyle, Entity, FocusHandle,
    Hsla, InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, RenderOnce, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, accesskit::Role, anchored, canvas, div, fill,
    linear_color_stop, linear_gradient, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings;
use wings_i18n::tabs::tab_count;
use wings_icons::generated::Icon;
use wings_tokens::generated::{colors, font_size, line_height_px, radius, spacing};
use wings_ui::tooltip::{TipKind as TK, TooltipTimingExt as _};
use wings_ui::{Theme, icon::icon, z_order};

const TAB_HEIGHT: f32 = 32.0;
const TAB_GAP: f32 = 4.0;
const TAB_PAD: f32 = 12.0;
const PIN_ICON: f32 = 12.0;
const CLOSE_WIDTH: f32 = 24.0;
const CLOSE_ICON: f32 = 11.0;
/// The label fades out this far in front of the close button.
const CLOSE_FADE: f32 = 16.0;
/// A clipped label fades over its last 14px.
const CLIP_FADE: f32 = 14.0;
const EDGE_FADE: f32 = 20.0;
const SLACK: f32 = 2.0;
const CLOSE_GROUP: &str = "portal-tab-close";
const SCROLL_BUTTON: (f32, f32) = (24.0, spacing::PORTAL_ROW_CHROME);
const SCROLL_ICON: f32 = 12.0;
const SCROLL_TIME: Duration = Duration::from_millis(240);
const HINT_SIZE: f32 = 10.0;
/// Accent wash over the tabs of a selection.
const SELECTED_WASH: f32 = 0.14;

struct Press {
    id: String,
    at: Point<Pixels>,
}

struct Glide {
    from: f32,
    to: f32,
    start: Instant,
}

/// What the strip remembers between frames.
#[derive(Default)]
struct Strip {
    scroll: ScrollHandle,
    focus: HashMap<String, (usize, FocusHandle)>,
    selected: HashSet<String>,
    anchor: Option<String>,
    hovered: Option<String>,
    clipped: HashMap<String, Rc<Cell<bool>>>,
    press: Option<Press>,
    /// The press became a drag, so its release is no click.
    dragged: bool,
    front: Option<(String, usize)>,
    width: Pixels,
    more: (bool, bool),
    /// The scroll buttons in the last frame.
    drawn: (bool, bool),
    glide: Option<Glide>,
}

impl Strip {
    /// ⌥- or Ctrl-click (`tab-selection.ts`, `toggleTabSelected`).
    fn toggle(&mut self, id: &str, active: Option<&str>) {
        if self.selected.is_empty() {
            self.selected.extend(active.map(str::to_owned));
        }
        if !self.selected.remove(id) {
            self.selected.insert(id.to_owned());
        }
        self.anchor = Some(id.to_owned());
        if self.selected.len() <= 1 {
            self.clear();
        }
    }

    /// Shift-click: everything from the anchor to `id`.
    fn range(&mut self, id: &str, tabs: &[TabItem]) {
        let place = |id: &str| tabs.iter().position(|t| t.id == id);
        let anchor = self.anchor.as_deref().and_then(place);
        let anchor = anchor.or_else(|| tabs.iter().position(|t| t.active));
        let (Some(a), Some(b)) = (anchor, place(id)) else {
            return;
        };
        self.anchor = Some(tabs[a].id.clone());
        let ids = tabs[a.min(b)..=a.max(b)].iter();
        self.selected = ids.map(|t| t.id.clone()).collect();
        if self.selected.len() <= 1 {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// The tabs a press on `id` drags, in strip order.
    fn load(&self, id: &str, tabs: &[TabItem]) -> Vec<String> {
        let picked = |t: &&TabItem| self.selected.contains(&t.id);
        let all: Vec<String> = tabs.iter().filter(picked).map(|t| t.id.clone()).collect();
        if all.len() > 1 && self.selected.contains(id) {
            all
        } else {
            vec![id.to_owned()]
        }
    }

    fn overflow(&self) -> (bool, bool) {
        let (at, end) = (
            -design(self.scroll.offset().x),
            design(self.scroll.max_offset().x),
        );
        (at > SLACK, at < end - SLACK)
    }

    fn set_x(&self, x: f32) {
        self.scroll.set_offset(point(px(x), self.scroll.offset().y));
    }
}

/// The tab strip with its `+` button.
#[derive(IntoElement)]
pub(super) struct TabStrip {
    /// In strip order, pinned ones first.
    pub(super) tabs: Vec<TabItem>,
    pub(super) workspace_track: bool,
    pub(super) theme: Theme,
    pub(super) on_action: ShellActionHandler,
    /// The switch-to-tab keys are held: show the tab numbers.
    pub(super) numbers: bool,
}

type State = Entity<Strip>;

fn toggles(m: Modifiers) -> bool {
    !m.platform && (m.alt || (!cfg!(target_os = "macos") && m.control))
}

/// The ring sits inside the tab: the scrolling row would clip one around it.
fn focus_ring(theme: &Theme) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme.focus_ring(),
        offset: point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(spacing::PORTAL_FOCUS_RING_WIDTH),
        inset: true,
    }]
}

/// `top` over `bottom`, where both let light through.
fn layered(bottom: Hsla, top: Hsla) -> Hsla {
    let (b, t) = (gpui::Rgba::from(bottom), gpui::Rgba::from(top));
    let a = t.a + b.a * (1.0 - t.a);
    let mix = |b_c: f32, t_c: f32| (t_c * t.a + b_c * b.a * (1.0 - t.a)) / a.max(f32::EPSILON);
    let mixed = gpui::Rgba {
        r: mix(b.r, t.r),
        g: mix(b.g, t.g),
        b: mix(b.b, t.b),
        a,
    };
    mixed.into()
}

/// Covers `bounds` with `color`, starting from nothing at its left (`angle` 90) or right (270).
fn fade(bounds: Bounds<Pixels>, angle: f32, color: Hsla, window: &mut Window) {
    let clear = linear_color_stop(color.opacity(0.0), 0.0);
    let paint = linear_gradient(angle, clear, linear_color_stop(color, 1.0));
    window.paint_quad(fill(bounds, paint));
}

impl TabStrip {
    fn active(&self) -> Option<&str> {
        self.tabs.iter().find(|t| t.active).map(|t| t.id.as_str())
    }

    /// Forgets closed tabs and brings a new front tab into view.
    fn settle(&self, state: &State, window: &mut Window, cx: &mut App) {
        let active = self.active().map(str::to_owned);
        state.update(cx, |s, cx| {
            s.sync_focus(&self.tabs, window, cx);
            s.clipped.retain(|id, _| s.focus.contains_key(id));
            s.selected.retain(|id| s.focus.contains_key(id));
            let front = active.map(|id| (id, self.tabs.len()));
            // A scroll button that comes or goes is no new width.
            let buttons = usize::from(s.drawn.0) + usize::from(s.drawn.1);
            let width = s.scroll.bounds().size.width + px(SCROLL_BUTTON.0) * buttons as f32;
            if s.front != front || (s.width - width).abs() > px(0.5) {
                s.width = width;
                if let Some((id, _)) = &front {
                    let at = self.tabs.iter().position(|t| t.id == *id).unwrap_or(0);
                    // The last tab brings the + along.
                    let last = at + 1 == self.tabs.len();
                    s.scroll.scroll_to_item(at + usize::from(last));
                    s.glide = None;
                }
                s.front = front;
            }
        });
    }

    /// Follows the pointer from the press on: a short move is a click, a longer one a drag.
    fn watch_pointer(&self, state: &State) -> impl IntoElement + use<> {
        let (moves, ups) = (state.clone(), state.clone());
        let (tabs, on_action) = (Rc::new(self.tabs.clone()), self.on_action.clone());
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let id = window.window_handle().window_id();
                    if event.pressed_button != Some(MouseButton::Left) {
                        // The release went to another window.
                        moves.update(cx, |s, _| s.press = None);
                        if tab_drag::is_dragging(id, cx) {
                            tab_drag::end(cx);
                        }
                        return;
                    }
                    if tab_drag::is_dragging(id, cx) {
                        return tab_drag::follow(event.position, window, cx);
                    }
                    let load = moves.update(cx, |s, _| {
                        let press = s.press.as_ref()?;
                        let way = event.position - press.at;
                        if f32::from(way.x).hypot(f32::from(way.y)) < tab_drag::THRESHOLD {
                            return None;
                        }
                        let id = s.press.take()?.id;
                        s.dragged = true;
                        let tab = tabs.iter().find(|t| t.id == id)?;
                        let ids = s.load(&id, &tabs);
                        let label = if ids.len() > 1 {
                            tab_count(ids.len()).into()
                        } else {
                            SharedString::from(tab.title.clone())
                        };
                        Some(Load {
                            ids,
                            pinned: tab.pinned,
                            link: tab.has_session,
                            label,
                        })
                    });
                    if let Some(load) = load {
                        tab_drag::start(load, event.position, window, cx);
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    let _ = ups.update(cx, |s, _| s.press.take());
                    if tab_drag::is_dragging(window.window_handle().window_id(), cx) {
                        let landed = tab_drag::has_target(cx);
                        tab_drag::release(event.position, &on_action, window, cx);
                        if landed {
                            ups.update(cx, |s, _| s.clear());
                        }
                    }
                });
            },
        )
        .size_0()
    }

    /// The insertion mark, and the ends of a long strip fading out.
    fn overlay(&self, state: &State) -> impl IntoElement + use<> {
        let (state, theme) = (state.clone(), self.theme);
        let ids: Vec<String> = self.tabs.iter().map(|t| t.id.clone()).collect();
        canvas(
            |_, _, _| {},
            move |_, (), window, cx| {
                let scroll = state.read(cx).scroll.clone();
                let bounds = scroll.bounds();
                let more = state.read(cx).overflow();
                if state.read(cx).more != more {
                    let state = state.clone();
                    cx.defer(move |cx| {
                        state.update(cx, |s, cx| {
                            s.more = more;
                            cx.notify();
                        });
                    });
                }
                let strip = |left: Pixels| {
                    Bounds::new(
                        point(left, bounds.top()),
                        size(px(EDGE_FADE), bounds.size.height),
                    )
                };
                if !theme.has_backdrop() {
                    if more.0 {
                        fade(strip(bounds.left()), 270.0, theme.stage(), window);
                    }
                    if more.1 {
                        fade(
                            strip(bounds.right() - px(EDGE_FADE)),
                            90.0,
                            theme.stage(),
                            window,
                        );
                    }
                }
                let id = window.window_handle().window_id();
                if tab_drag::is_dragging(id, cx) {
                    window.set_window_cursor_style(if tab_drag::has_target(cx) {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::OperationNotAllowed
                    });
                }
                let Some(before) = tab_drag::mark(id, cx) else {
                    return;
                };
                let at = before.and_then(|b| ids.iter().position(|id| *id == b));
                let place = scroll.bounds_for_item(at.unwrap_or(ids.len().saturating_sub(1)));
                if let Some(tab) = place {
                    let x = if at.is_some() {
                        tab.left()
                    } else {
                        tab.right()
                    };
                    let ink = if theme.is_dark() {
                        colors::PORTAL_RAW_PURE_WHITE
                    } else {
                        colors::PORTAL_RAW_BLACK
                    };
                    let origin = point(x + scroll.offset().x, tab.top() + tab.size.height * 0.2);
                    let line = Bounds::new(origin, size(px(1.0), tab.size.height * 0.6));
                    window.paint_quad(fill(line, theme.color(ink)));
                }
            },
        )
        .size_0()
    }

    fn scroll_button(&self, right: bool, state: &State) -> impl IntoElement + use<> {
        let (id, glyph) = if right {
            ("portal-tab-scroll-right", Icon::ChevronRight)
        } else {
            ("portal-tab-scroll-left", Icon::ChevronLeft)
        };
        let (theme, state) = (self.theme, state.clone());
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .group(id)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .w(px(SCROLL_BUTTON.0))
            .h(px(SCROLL_BUTTON.1))
            .border_1()
            .border_color(theme.transparent())
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .cursor_pointer()
            .hover(move |s| {
                s.bg(theme.chrome_hover())
                    .border_color(theme.border_hairline())
            })
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, _, cx| {
                let still = cx.reduce_motion();
                state.update(cx, |s, cx| {
                    let view = design(s.scroll.bounds().size.width);
                    let step = (view * 0.65).round().max(120.0);
                    let from = design(s.scroll.offset().x);
                    let to = if right { from - step } else { from + step };
                    let to = to.clamp(-design(s.scroll.max_offset().x), 0.0);
                    if still {
                        s.set_x(to);
                    } else {
                        let start = Instant::now();
                        s.glide = Some(Glide { from, to, start });
                    }
                    cx.notify();
                });
            })
            .child(
                icon(glyph, SCROLL_ICON, theme.text_secondary())
                    .group_hover(id, move |s| s.text_color(theme.text_primary())),
            )
    }

    fn tab(&self, at: usize, state: &State, window: &Window, cx: &App) -> Stateful<gpui::Div> {
        let (tab, theme) = (&self.tabs[at], self.theme);
        let s = state.read(cx);
        let dragging = tab_drag::is_dragging(window.window_handle().window_id(), cx);
        let hovered = !dragging && s.hovered.as_ref() == Some(&tab.id);
        let selected = s.selected.contains(&tab.id);
        let (_, focus) = &s.focus[&tab.id];
        let ringed = focus.is_focused(window) && window.last_input_was_keyboard();
        let held = tab_drag::dragged(window.window_handle().window_id(), cx).contains(&tab.id);
        let closeable = tab_is_closeable(tab);
        let shows_close = closeable && (hovered || ringed);
        let clipped = s.clipped.get(&tab.id).cloned().unwrap_or_default();

        let (rest, over) = if tab.active {
            (theme.nav_fill_selected(), theme.nav_fill_selected())
        } else {
            (theme.transparent(), theme.nav_fill_hover())
        };
        let ink = if tab.active {
            theme.nav_ink_active()
        } else {
            theme.nav_ink()
        };
        let wash = theme.focus_ring().opacity(SELECTED_WASH);
        let paint = |fill: Hsla| if selected { layered(fill, wash) } else { fill };
        let (bg, hover_bg) = (paint(rest), paint(over));
        let surface = theme.stage().blend(if hovered { hover_bg } else { bg });

        // A live mark takes a 13px lane; a stored chat keeps the lane's inset without one.
        let marked = resolve_tab_mark(tab).is_some();
        let (pad, gap) = match (marked, tab.has_session) {
            (true, _) => (24.0, 4.0),
            (false, true) => (24.0, 6.0),
            (false, false) => (TAB_PAD, 6.0),
        };
        let number = (self.numbers && self.tabs.len() > 1 && at < 9).then(|| at + 1);
        let id = tab.id.clone();
        let key = SharedString::from(format!("portal-tab-{}", tab.id));
        let selector = key.clone();

        let mut el = div()
            .id(key)
            .debug_selector(move || selector.to_string())
            .relative()
            .role(Role::Tab)
            .aria_label(tab.title.clone())
            .aria_selected(tab.active)
            .when_some(spoken(tab), |el, state| el.aria_description(state))
            .track_focus(focus)
            .focus_visible(move |s| s.shadow(focus_ring(&theme)))
            .h(px(TAB_HEIGHT))
            .pl(px(pad))
            .pr(px(TAB_PAD))
            .map(|el| title_track(el, self.workspace_track))
            .flex()
            .items_center()
            .gap(px(gap))
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .bg(bg)
            .text_color(ink)
            .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
            .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
            .font_weight(if tab.active {
                Theme::weight_medium()
            } else {
                Theme::weight_regular()
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg).text_color(theme.nav_ink_active()))
            .when(held, |el| el.opacity(tab_drag::HELD_OPACITY));
        // The name shows in full only where it is cut off.
        if clipped.get() && !tab.title.is_empty() {
            let t = SharedString::from(tab.title.clone());
            el = el.timed_tooltip(TK::Default, move |_, cx| text_tooltip(t.clone(), theme, cx));
        }
        el = self.tab_input(el, tab, state);
        if let Some(number) = number {
            el = el.child(self.number(number, marked || !tab.has_session));
        } else if let Some(mark) = render_tab_mark(tab, &theme) {
            el = el.child(mark);
        }
        if tab.pinned {
            el = el.child(icon(Icon::Pin, PIN_ICON, theme.text_tertiary()));
        }
        el = el.child(label(
            tab.title.clone(),
            clipped,
            shows_close,
            held,
            surface,
        ));
        if closeable {
            el = el.child(self.close_button(id, shows_close, hovered || ringed));
        }
        el
    }

    /// The tab's number in place of its mark (`tab-key-hints.tsx`).
    fn number(&self, number: usize, marked: bool) -> impl IntoElement + use<> {
        let hint = div()
            .debug_selector(move || format!("portal-tab-number-{number}"))
            .flex_none()
            .w(px(super::TAB_MARK_SIZE))
            .flex()
            .justify_center()
            .text_size(px(HINT_SIZE))
            .line_height(px(HINT_SIZE))
            .font_weight(Theme::weight_semibold())
            .text_color(self.theme.text_secondary())
            .child(number.to_string());
        // Without a mark the number stands in the lane left of the name.
        hint.when(!marked, |el| el.ml(px(-19.0)))
    }

    fn close_button(&self, id: String, shown: bool, live: bool) -> AnyElement {
        let (theme, on_action) = (self.theme, self.on_action.clone());
        let selector = format!("portal-tab-close-{id}");
        let key = SharedString::from(selector.clone());
        div()
            .id(key)
            .group(CLOSE_GROUP)
            .when(shown && live, |el| el.debug_selector(move || selector))
            .absolute() // wings:allow-absolute: lies over the end of the label while shown
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(CLOSE_WIDTH))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(!shown || !live, |el| el.invisible())
            .on_mouse_down(MouseButton::Left, |event, window, cx| {
                // A ⌘-press closes through the tab itself.
                if !event.modifiers.platform {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_action(ShellAction::CloseTab(id.clone()), window, cx);
            })
            .child(
                icon(Icon::Close, CLOSE_ICON, theme.text_tertiary())
                    .group_hover(CLOSE_GROUP, move |s| s.text_color(theme.text_primary())),
            )
            .into_any_element()
    }

    fn tab_input(
        &self,
        el: Stateful<gpui::Div>,
        tab: &TabItem,
        state: &State,
    ) -> Stateful<gpui::Div> {
        let act = self.on_action.clone();
        let id = tab.id.clone();
        let el = el.on_click({
            let (act, id, state) = (act.clone(), id.clone(), state.clone());
            move |event, window, cx| {
                let dragged = state.update(cx, |s, _| std::mem::take(&mut s.dragged));
                let picks = matches!(event, ClickEvent::Mouse(m)
                    if m.down.modifiers.shift || toggles(m.down.modifiers) || m.down.modifiers.platform);
                if !dragged && !picks {
                    state.update(cx, |s, _| s.clear());
                    act(ShellAction::SelectTab(id.clone()), window, cx);
                }
            }
        });
        let el = el.on_mouse_down(MouseButton::Left, {
            let (act, id, state) = (act.clone(), id.clone(), state.clone());
            let (tabs, closeable) = (self.tabs.clone(), tab_is_closeable(tab));
            move |event, window, cx| {
                // The message field keeps the keyboard.
                window.prevent_default();
                let m = event.modifiers;
                if m.platform {
                    if closeable {
                        cx.stop_propagation();
                        act(ShellAction::CloseTab(id.clone()), window, cx);
                    }
                    return;
                }
                let active = tabs.iter().find(|t| t.active).map(|t| t.id.as_str());
                state.update(cx, |s, cx| {
                    s.dragged = false;
                    if m.shift {
                        s.range(&id, &tabs);
                        cx.notify();
                    } else if toggles(m) {
                        s.toggle(&id, active);
                        cx.notify();
                    } else {
                        let (id, at) = (id.clone(), event.position);
                        s.press = Some(Press { id, at });
                    }
                });
            }
        });
        let el = el.on_mouse_down(MouseButton::Right, {
            let (act, id) = (act.clone(), id.clone());
            move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                let at = (design(event.position.x), design(event.position.y));
                act(ShellAction::OpenTabMenu(id.clone(), Some(at)), window, cx);
            }
        });
        let el = el.on_aux_click({
            let (act, id, can) = (act.clone(), id.clone(), tab_is_closeable(tab));
            move |event, window, cx| {
                if let Some(action) = tab_aux_click_action(&id, can, false, event) {
                    cx.stop_propagation();
                    act(action, window, cx);
                }
            }
        });
        let el = el.on_hover({
            let (id, state) = (id.clone(), state.clone());
            move |over, _, cx| {
                state.update(cx, |s, cx| {
                    if *over {
                        s.hovered = Some(id.clone());
                    } else if s.hovered.as_ref() == Some(&id) {
                        s.hovered = None;
                    }
                    cx.notify();
                });
            }
        });
        let (state, can) = (state.clone(), tab_is_closeable(tab));
        let ids: Vec<String> = self.tabs.iter().map(|t| t.id.clone()).collect();
        el.on_key_down(move |event, window, cx| {
            on_key((&id, can), &ids, event, &state, &act, window, cx);
        })
    }
}

/// What a screen reader says about a tab beside its name.
fn spoken(tab: &TabItem) -> Option<&'static str> {
    Some(match resolve_tab_mark(tab)? {
        TabMarkKind::Spinner => strings::SIDEBAR_ROW_SESSION_RUNNING,
        TabMarkKind::Orbit => strings::SIDEBAR_ROW_BACKGROUND_RUNNING,
        TabMarkKind::NeedsInput => strings::SIDEBAR_ROW_NEEDS_INPUT,
        TabMarkKind::Unread => strings::SIDEBAR_ROW_FINISHED_UNREAD,
    })
}

/// Keys of a focused tab. Enter and Space select it as a click does.
fn on_key(
    (id, can_close): (&str, bool),
    ids: &[String],
    event: &KeyDownEvent,
    state: &State,
    act: &ShellActionHandler,
    window: &mut Window,
    cx: &mut App,
) {
    let m = event.keystroke.modifiers;
    let key = event.keystroke.key.as_str();
    let Some(at) = ids.iter().position(|i| i == id) else {
        return;
    };
    if key == "menu" || (key == "f10" && m.shift) {
        let s = state.read(cx);
        let dx = s.scroll.offset().x;
        let center = s.scroll.bounds_for_item(at).map(|b| b.center());
        let place = center.map(|c| (design(c.x + dx), design(c.y)));
        cx.stop_propagation();
        act(ShellAction::OpenTabMenu(id.to_owned(), place), window, cx);
        return;
    }
    if m.modified() {
        return;
    }
    let next = match key {
        "delete" if can_close => {
            cx.stop_propagation();
            return act(ShellAction::CloseTab(id.to_owned()), window, cx);
        }
        "home" => 0,
        "end" => ids.len() - 1,
        "left" => (at + ids.len() - 1) % ids.len(),
        "right" => (at + 1) % ids.len(),
        _ => return,
    };
    cx.stop_propagation();
    let focus = state.update(cx, |s, _| {
        s.scroll.scroll_to_item(next);
        s.focus.get(&ids[next]).map(|(_, handle)| handle.clone())
    });
    if let Some(focus) = focus {
        window.focus(&focus, cx);
    }
}

impl RenderOnce for TabStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("portal-tab-strip", cx, |_, _| Strip::default());
        self.settle(&state, window, cx);
        let id = window.window_handle().window_id();
        let kinds = self.tabs.iter().map(|t| (t.id.clone(), t.pinned)).collect();
        let scroll = state.read(cx).scroll.clone();
        tab_drag::note_strip(id, kinds, &scroll, cx);
        let gliding = state.update(cx, |s, _| {
            let Some(g) = &s.glide else {
                return false;
            };
            let done = g.start.elapsed().as_secs_f32() / SCROLL_TIME.as_secs_f32();
            let ease = 1.0 - (1.0 - done.min(1.0)).powi(3);
            let x = g.from + (g.to - g.from) * ease;
            s.set_x(x);
            if done >= 1.0 {
                s.glide = None;
            }
            true
        });
        if gliding {
            window.request_animation_frame();
        }
        let more = state.update(cx, |s, _| {
            s.drawn = s.more;
            s.more
        });
        let mut row = div()
            .id("portal-tab-scroller")
            .size_full()
            .flex()
            .items_center()
            .gap(px(TAB_GAP))
            .overflow_x_scroll()
            .track_scroll(&scroll);
        for at in 0..self.tabs.len() {
            row = row.child(self.tab(at, &state, window, cx));
        }
        let row = row.child(
            // One item, so that no gap follows the button in a full strip.
            div()
                .flex_grow_1()
                .flex_shrink_0()
                .h_full()
                .flex()
                .items_center()
                .child(build_new_tab_button(&self.theme, &self.on_action))
                .child(super::tab_bar_drag_spacer()),
        );
        let view = div()
            .debug_selector(|| "portal-tab-strip".to_owned())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(row)
            .child(self.overlay(&state))
            .child(self.watch_pointer(&state));
        let ghost = tab_drag::ghost(id, &self.theme, cx).map(|(at, chip)| {
            let chip = anchored().position(at).child(chip.surface());
            z_order::deferred_layer(chip, z_order::TOAST)
        });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .when(more.0, |el| el.child(self.scroll_button(false, &state)))
            .child(view)
            .when(more.1, |el| el.child(self.scroll_button(true, &state)))
            .children(ghost)
    }
}

#[path = "tab_focus.rs"]
mod tab_focus;

#[path = "tab_label.rs"]
mod tab_label;
use tab_label::label;

#[cfg(test)]
#[path = "tab_strip_tests.rs"]
mod tests;
