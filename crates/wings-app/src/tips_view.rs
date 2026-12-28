//! Drawing of the tip bubble, its point and the outline of what it is about (`tip-bubble.tsx`,
//! `tips.css`).

use std::time::Duration;
use wings_ui::scale::px;

use gpui::{
    Anchor, Animation, AnimationExt, Context, Div, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathBuilder, Stateful, StatefulInteractiveElement, Styled,
    accesskit::Role, anchored, canvas, div, point, prelude::FluentBuilder,
};
use wings_i18n::generated::strings as s;
use wings_icons::generated::Icon;
use wings_tokens::generated::{font_size, line_height_px, radius};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::theme::FONT_MONO;
use wings_ui::z_order::{POPOVER, deferred_layer};

use super::super::tour::Area;
use super::{Words, Ws, retire};

const WIDTH: f32 = 288.0;
const GAP: f32 = 6.0;
/// The point is 16 wide at its base and 7 high.
const ARROW: f32 = 7.0;
const ARROW_HALF: f32 = 8.0;
const MARGIN: f32 = 12.0;
/// Room a bubble needs above or below what it points at.
const ROOM: f32 = 130.0;

/// The side with room: the wanted one, its opposite, then any other.
pub(super) fn side_with_room(wanted: &str, at: Area, (w, h): (f32, f32)) -> &'static str {
    let wide = WIDTH + GAP + ARROW + MARGIN;
    let fits = |side: &str| match side {
        "top" => at.y >= ROOM,
        "bottom" => h - at.y - at.h >= ROOM,
        "left" => at.x >= wide,
        _ => w - at.x - at.w >= wide,
    };
    let order = match wanted {
        "right" => ["right", "left", "bottom", "top"],
        "left" => ["left", "right", "bottom", "top"],
        "bottom" => ["bottom", "top", "right", "left"],
        _ => ["top", "bottom", "right", "left"],
    };
    let side = order.into_iter().find(|side| fits(side));
    side.unwrap_or(order[0])
}

/// The bubble's point, for a bubble at `side` of its target.
fn arrow(side: &'static str, theme: &Theme) -> impl IntoElement {
    let fill = theme.brand();
    let (w, h) = match side {
        "top" | "bottom" => (ARROW_HALF * 2.0, ARROW),
        _ => (ARROW, ARROW_HALF * 2.0),
    };
    let paint = canvas(
        |_, _, _| (),
        move |b, (), window, _| {
            let (left, top, right, bottom) = (b.left(), b.top(), b.right(), b.bottom());
            let center = b.center();
            let corners = match side {
                "top" => [point(left, top), point(right, top), point(center.x, bottom)],
                "bottom" => [
                    point(left, bottom),
                    point(right, bottom),
                    point(center.x, top),
                ],
                "left" => [
                    point(left, top),
                    point(left, bottom),
                    point(right, center.y),
                ],
                _ => [
                    point(right, top),
                    point(right, bottom),
                    point(left, center.y),
                ],
            };
            let mut path = PathBuilder::fill();
            path.add_polygon(&corners, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, fill);
            }
        },
    );
    paint.w(px(w)).h(px(h)).flex_none()
}

fn bubble(words: &Words, theme: &Theme, cx: &Context<Ws>) -> Stateful<Div> {
    let ink = theme.text_on_brand();
    let keys = words.keys.iter().map(|key| {
        div()
            .px(px(4.0))
            .rounded(px(3.2))
            .border_1()
            .border_color(ink.opacity(0.22))
            .bg(ink.opacity(0.12))
            .text_color(ink.opacity(0.88))
            .font_family(FONT_MONO)
            .text_size(px(10.0))
            .child(key.clone())
    });
    let title = div().font_weight(FontWeight::SEMIBOLD);
    let title = title.child(words.title.clone());
    let text = div().mt(px(2.0)).text_color(ink.opacity(0.85));
    let column = div()
        .flex_1()
        .min_w_0()
        .when(!words.title.is_empty(), |el| el.child(title))
        .child(text.child(words.text.clone()))
        .when(!words.keys.is_empty(), |el| {
            el.child(div().mt(px(8.0)).flex().gap(px(4.0)).children(keys))
        });
    let close = div()
        .id("tip-close")
        .debug_selector(|| "tip-close".to_owned())
        .role(Role::Button)
        .aria_label(s::TIPS_CLOSE)
        .flex_none()
        .p(px(2.0))
        .mt(px(-2.0))
        .mr(px(-2.0))
        .rounded(px(3.0))
        .cursor_pointer()
        .hover(move |s| s.bg(ink.opacity(0.15)))
        .on_click(cx.listener(|ws, _, _, cx| retire(ws, cx)))
        .child(icon(Icon::Close, 14.0, ink.opacity(0.7)));
    div()
        .id("tip-bubble")
        .debug_selector(|| "tip-bubble".to_owned())
        .role(Role::Status)
        .aria_label(format!("{} {}", words.title, words.text))
        .w(px(WIDTH))
        .p(px(10.0))
        .flex()
        .items_start()
        .gap(px(8.0))
        .rounded(px(radius::RADIUS_LG))
        .bg(theme.brand())
        .text_color(ink)
        .font_family(wings_ui::faces::body())
        .text_size(px(font_size::PORTAL_TYPE_CAPTION_SIZE))
        .line_height(px(line_height_px::PORTAL_BREADCRUMB_LINE))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(column)
        .child(close)
}

/// Draws the bubble over the window.
pub(crate) fn attach(ws: &Ws, root: Div, theme: &Theme, cx: &Context<Ws>) -> Div {
    let shown = ws.live.secret_prompts.tips.shown.as_ref();
    let Some((shown, at)) = shown.and_then(|shown| Some((shown, shown.at?))) else {
        return root;
    };
    let side = side_with_room(&shown.side, at, shown.view);
    let (mid_x, mid_y) = (at.x + at.w / 2.0, at.y + at.h / 2.0);
    let (right, bottom, far) = (at.x + at.w, at.y + at.h, GAP + ARROW);
    // Which point of the bubble goes where, and the point's own top left corner.
    let (corner, spot, tip) = match side {
        "top" => (
            Anchor::BottomCenter,
            (mid_x, at.y - far),
            (mid_x - ARROW_HALF, at.y - far),
        ),
        "bottom" => (
            Anchor::TopCenter,
            (mid_x, bottom + far),
            (mid_x - ARROW_HALF, bottom + GAP),
        ),
        "left" => (
            Anchor::RightCenter,
            (at.x - far, mid_y),
            (at.x - far, mid_y - ARROW_HALF),
        ),
        _ => (
            Anchor::LeftCenter,
            (right + far, mid_y),
            (right + GAP, mid_y - ARROW_HALF),
        ),
    };
    // A whole area is outlined inside its own edge, where nothing cuts the line off.
    let region = matches!(shown.target, "sessions-sidebar" | "composer");
    let out = if region { 0.0 } else { 5.0 };
    let brand = theme.brand();
    let ring = div()
        .debug_selector(|| "tip-target".to_owned())
        .w(px(at.w + out * 2.0))
        .h(px(at.h + out * 2.0))
        .border_2()
        .border_color(brand)
        .rounded(px(radius::RADIUS_LG));
    let pulse = Animation::new(Duration::from_millis(1_800));
    let pulse = pulse.repeat().with_max_fps(12.0);
    let ring = ring.with_animation("tip-ring", pulse, move |ring, t| {
        let dip = 1.0 - (t * 2.0 - 1.0).abs();
        ring.border_color(brand.opacity(1.0 - 0.55 * dip))
    });
    let place = |x: f32, y: f32| anchored().position(point(px(x), px(y)));
    let body = place(spot.0, spot.1)
        .anchor(corner)
        .snap_to_window_with_margin(px(MARGIN))
        .child(bubble(&shown.words, theme, cx));
    let layer = div()
        .child(place(at.x - out, at.y - out).child(ring))
        .child(body)
        .child(place(tip.0, tip.1).child(arrow(side, theme)));
    root.child(deferred_layer(layer, POPOVER))
}
