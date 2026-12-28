//! One entry of the left rail. The same row is drawn at every width: its height, padding, glyph and
//! label follow how far the rail is unfolded (`portal-shell.css`, `navProgressStyle`).

use std::time::Duration;
use wings_ui::scale::px;
use wings_ui::tooltip::{TipKind, TooltipTimingExt as _};

use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, AppContext, Context, Div, ElementId,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div, ease_out_quint,
    prelude::FluentBuilder,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{duration_ms, font_size, line_height_px, spacing};
use wings_ui::Theme;
use wings_ui::icon::{icon, spinner};
use wings_ui::shortcuts::with_hint;

use crate::model::{ShellAction, ShellActionHandler};
use crate::nav_rail::{
    RAIL_COLLAPSED_WIDTH, RAIL_ICON_COLLAPSED, RAIL_ICON_EXPANDED, RAIL_ROW_HEIGHT_EXPANDED,
    nav_tooltip_surface, render_alert_pip,
};

/// Width of the ring around an entry the keyboard is on.
const FOCUS_RING: f32 = 2.0;

/// Measures shared by all rows of one rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RailLook {
    /// `0` folded, `1` unfolded.
    pub(crate) progress: f32,
    tile: f32,
    gap: f32,
    narrowing: bool,
    /// Set after the rail was unfolded: the labels fade in once per value.
    pub(crate) fade: Option<usize>,
}

fn mix(folded: f32, unfolded: f32, progress: f32) -> f32 {
    folded + (unfolded - folded) * progress
}

impl RailLook {
    /// `tile` and `gap` are the folded rail's.
    pub(crate) fn new(progress: f32, (tile, gap): (f32, f32), narrowing: bool) -> Self {
        Self {
            progress,
            tile,
            gap,
            narrowing,
            fade: None,
        }
    }

    pub(crate) fn folded(&self) -> bool {
        self.progress == 0.0
    }

    pub(crate) fn between(&self, folded: f32, unfolded: f32) -> f32 {
        mix(folded, unfolded, self.progress)
    }

    /// Space between two entries.
    pub(crate) fn gap(&self) -> f32 {
        self.between(self.gap, 2.0)
    }

    pub(crate) fn height(&self) -> f32 {
        self.between(self.tile, RAIL_ROW_HEIGHT_EXPANDED)
    }

    pub(crate) fn glyph(&self) -> f32 {
        self.between(RAIL_ICON_COLLAPSED, RAIL_ICON_EXPANDED)
    }

    /// `(opacity, offset)` of a label; it is gone before the edge sweeps across it.
    pub(crate) fn label(&self) -> (f32, f32) {
        let (start, span) = if self.narrowing {
            (0.45, 0.55)
        } else {
            (0.3, 0.6)
        };
        let shown = ((self.progress - start) / span).clamp(0.0, 1.0);
        (shown, -8.0 * (1.0 - shown).powi(3))
    }

    pub(crate) fn count_opacity(&self) -> f32 {
        ((self.progress - 0.7) / 0.3).clamp(0.0, 1.0)
    }

    pub(crate) fn search_opacity(&self) -> f32 {
        ((self.progress - 0.75) / 0.25).clamp(0.0, 1.0)
    }

    /// The blue dot leaves as the count beside the label arrives.
    pub(crate) fn news_opacity(&self) -> f32 {
        1.0 - ((self.progress - 0.6) / 0.3).clamp(0.0, 1.0)
    }

    /// Shows a label at its place, fading in when the rail has just unfolded.
    pub(crate) fn place_label(&self, label: Div) -> AnyElement {
        let (opacity, shift) = self.label();
        if let Some(turn) = self.fade.filter(|_| self.progress >= 1.0) {
            let fade = Animation::new(Duration::from_millis(u64::from(
                duration_ms::PORTAL_MOTION_FAST,
            )))
            .with_easing(ease_out_quint());
            return label
                .relative()
                .with_animation(ElementId::from(("rail-label", turn)), fade, |el, t| {
                    el.opacity(t).left(px(-8.0 * (1.0 - t)))
                })
                .into_any_element();
        }
        label
            .relative()
            .opacity(opacity)
            .left(px(shift))
            .into_any_element()
    }
}

/// The hint of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RailTip {
    pub(crate) text: SharedString,
    /// Action whose shortcut stands beside the text.
    pub(crate) shortcut: Option<&'static str>,
    /// Also shown while the label is readable.
    pub(crate) always: bool,
}

impl Render for RailTipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let surface = nav_tooltip_surface(self.tip.text.clone(), &self.theme);
        match self.tip.shortcut {
            Some(action) => with_hint(surface, action),
            None => surface,
        }
    }
}

struct RailTipView {
    tip: RailTip,
    theme: Theme,
}

pub(crate) fn rail_tip(tip: RailTip, theme: Theme, cx: &mut App) -> AnyView {
    cx.new(|_| RailTipView { tip, theme }).into()
}

/// What one entry shows and does.
#[derive(Clone, Debug)]
pub(crate) struct RailRow {
    pub(crate) selector: String,
    pub(crate) label: SharedString,
    pub(crate) tip: RailTip,
    pub(crate) icon: Icon,
    pub(crate) spinning: bool,
    pub(crate) active: bool,
    /// Something here needs the user: a red dot at every width.
    pub(crate) alert: bool,
    /// Something new: a blue dot while there is no room for the count.
    pub(crate) news: bool,
    pub(crate) count: Option<SharedString>,
    pub(crate) action: ShellAction,
}

pub(crate) fn render_row(
    row: RailRow,
    look: RailLook,
    theme: &Theme,
    on_action: &ShellActionHandler,
) -> Stateful<Div> {
    let RailRow {
        selector, action, ..
    } = row;
    let (fill, hover_fill, ink) = if row.active {
        let fill = theme.nav_fill_selected();
        (fill, fill, theme.nav_ink_active())
    } else {
        (theme.rail_fill(), theme.nav_fill_hover(), theme.nav_ink())
    };
    let (hover_ink, ring) = (theme.nav_ink_active(), theme.focus_ring());
    let (glyph, height) = (look.glyph(), look.height());
    let dot = if row.alert {
        Some((theme.status_error_ink(), 1.0))
    } else if row.news {
        Some((theme.brand(), look.news_opacity())).filter(|(_, shown)| *shown > 0.0)
    } else {
        None
    };
    let picture = if row.spinning {
        spinner(glyph, ink)
    } else {
        icon(row.icon, glyph, ink)
    };
    let icon_box = div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(glyph))
        .child(picture)
        .when_some(dot, |el, (color, shown)| {
            el.child(render_alert_pip(color, theme).opacity(shown))
        });
    let folded_side = (RAIL_COLLAPSED_WIDTH - 2.0 * spacing::PORTAL_SPACE_COMPACT - height) / 2.0;
    let (tip, tip_theme) = (row.tip, *theme);
    let (handler, fold) = (on_action.clone(), on_action.clone());
    let point = on_action.clone();
    let page = match &action {
        ShellAction::SelectNav(page) => Some(*page),
        _ => None,
    };
    let id = SharedString::from(selector.clone());
    let name = row.label.clone();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .flex_none()
        .flex()
        .items_center()
        .overflow_hidden()
        .h(px(height))
        .mx(px(look.between(folded_side, 0.0)))
        .px(px(look.between((height - glyph) / 2.0, 8.0) - FOCUS_RING))
        .gap(px(look.between(16.0, 10.0)))
        .rounded(px(look.between(8.0, 6.0)))
        .border(px(FOCUS_RING))
        .border_color(theme.transparent())
        .bg(fill)
        .text_color(ink)
        .text_size(px(font_size::PORTAL_TYPE_BODY_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .font_weight(if row.active {
            Theme::weight_semibold()
        } else {
            Theme::weight_regular()
        })
        .cursor_pointer()
        .hover(move |s| s.bg(hover_fill).text_color(hover_ink))
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .focus_visible(move |s| s.border_color(ring))
        // A click leaves the keyboard where it was; only Tab puts it here.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .when(look.folded() || tip.always, |el| {
            el.timed_tooltip(TipKind::Default, move |_, cx| {
                rail_tip(tip.clone(), tip_theme, cx)
            })
        })
        .when_some(page, |el, page| {
            el.on_hover(move |on, w, cx| point(ShellAction::PointAtNav(on.then_some(page)), w, cx))
        })
        .on_click(move |_, window, cx| handler(action.clone(), window, cx))
        .on_key_down(move |event, window, cx| {
            let key = &event.keystroke;
            if key.key == "[" && !key.modifiers.modified() && !event.is_held {
                cx.stop_propagation();
                fold(ShellAction::ToggleRail, window, cx);
            }
        })
        .child(icon_box)
        .when(!look.folded(), |el| {
            let label = div().min_w_0().flex_1().truncate().child(row.label);
            el.child(look.place_label(label))
                .when_some(row.count, |el, count| {
                    el.child(
                        div()
                            .flex_none()
                            .opacity(look.count_opacity())
                            .text_size(px(font_size::PORTAL_TYPE_MICRO_SIZE))
                            .text_color(theme.nav_count_ink())
                            .child(count),
                    )
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_follow_the_width() {
        let at = |p| RailLook::new(p, (40.0, 8.0), false);
        let all = |l: RailLook| (l.height(), l.glyph(), l.gap());
        assert_eq!(all(at(0.0)), (40.0, 20.0, 8.0));
        assert_eq!(all(at(0.5)), (36.0, 18.0, 5.0));
        assert_eq!(all(at(1.0)), (32.0, 16.0, 2.0));
        assert_eq!((at(0.0).label().0, at(1.0).label()), (0.0, (1.0, 0.0)));
        // Narrowing hides the label sooner than widening shows it.
        let narrowing = RailLook::new(0.45, (40.0, 8.0), true);
        assert!(narrowing.label().0 == 0.0 && at(0.45).label().0 > 0.2);
        assert_eq!((at(0.0).news_opacity(), at(1.0).news_opacity()), (1.0, 0.0));
        assert_eq!(
            (at(0.7).count_opacity(), at(1.0).count_opacity()),
            (0.0, 1.0)
        );
    }
}
