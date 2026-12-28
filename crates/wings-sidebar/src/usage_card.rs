//! "Share usage stats?" at the foot of the chat sidebar (`usage-stats-card.tsx`,
//! `usage-stats-card.css`): two answers, a link to the details, and a close button.
//!
//! The lattice art fades into the card from the leading edge. Its blend with the card's flat color
//! is worked out once per theme, off the UI thread, because GPUI has no blend modes.

use std::rc::Rc;
use std::sync::Arc;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Bounds, Corners, Div, Global, HighlightStyle, Hsla, InteractiveElement,
    InteractiveText, IntoElement, ParentElement, Pixels, RenderImage, Rgba, Stateful,
    StatefulInteractiveElement, Styled, StyledText, Task, UnderlineStyle, Window, canvas, div,
    linear_color_stop, linear_gradient, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings;
use wings_icons::artwork::CARD_LATTICE;
use wings_icons::generated::Icon;
use wings_tokens::generated::{
    self, ColorPair, colors, font_size, line_height_px, radius, spacing,
};
use wings_ui::Theme;
use wings_ui::artwork::bake;
use wings_ui::icon::icon;

use crate::style::agent_card_dark_shadows;

/// Figma's art: 18.175rem square, 9.55rem out past the card's edge, showing in full up to 4% of
/// the card's width and gone at 22%.
const ART_SIZE: f32 = 290.8;
const ART_LEFT: f32 = -152.8;
const ART_FULL: f32 = 0.04;
const ART_GONE: f32 = 0.22;
/// The close button sits 8px from the card's corner, 8px out into the 16px padding.
const CLOSE_OUT: f32 = 8.0;
const CLOSE_SIZE: f32 = 24.0;
const CLOSE_ICON: f32 = 12.0;

/// What a click on the card asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageCardAction {
    Share,
    Decline,
    Details,
    Later,
}

pub type UsageCardHandler = Rc<dyn Fn(UsageCardAction, &mut Window, &mut App)>;

fn token(theme: &Theme, name: &str, pair: ColorPair) -> Hsla {
    theme.token_color(name, pair)
}

/// The card's flat color: its fill over the sidebar's opaque ground.
fn card_color(theme: &Theme) -> Hsla {
    let ground = colors::PORTAL_SIDEBAR_OFFER_GROUND;
    let fill = colors::PORTAL_SIDEBAR_OFFER_FILL;
    token(theme, "portal-sidebar-offer-ground", ground).blend(token(
        theme,
        "portal-sidebar-offer-fill",
        fill,
    ))
}

/// CSS `invert(1) hue-rotate(180deg)`: turns the light-on-dark art dark-on-light in its own hues.
fn inverted([r, g, b]: [f32; 3]) -> [f32; 3] {
    let (r, g, b) = (1.0 - r, 1.0 - g, 1.0 - b);
    let shared = 0.426 * r + 1.43 * g + 0.144 * b;
    [shared - r, shared - g, shared - b].map(|v| v.clamp(0.0, 1.0))
}

/// One art pixel on the card: lightening in dark mode, inverted and multiplied in light.
fn art_pixel(card: [f32; 3], color: [f32; 3], alpha: f32, dark: bool) -> [f32; 3] {
    let art = if dark { color } else { inverted(color) };
    [0, 1, 2].map(|i| {
        let mixed = if dark {
            card[i].max(art[i])
        } else {
            card[i] * art[i]
        };
        card[i] + (mixed - card[i]) * alpha
    })
}

type ArtKey = ([u8; 3], bool);

/// The blended art of the theme in use; another theme replaces it.
struct CardArt {
    key: ArtKey,
    image: Option<Arc<RenderImage>>,
    _task: Task<()>,
}

impl Global for CardArt {}

fn card_art(theme: &Theme, cx: &mut App) -> Option<Arc<RenderImage>> {
    let color = Rgba::from(card_color(theme));
    let card = [color.r, color.g, color.b];
    let dark = theme.is_dark();
    let key = (card.map(|v| (v * 255.0).round() as u8), dark);
    if let Some(art) = cx.try_global::<CardArt>().filter(|art| art.key == key) {
        return art.image.clone();
    }
    let opacity = generated::opacity("portal-sidebar-offer-art-opacity");
    let opacity = opacity.map_or(1.0, |pair| theme.scalar(pair));
    let baked = cx.background_executor().spawn(async move {
        bake(CARD_LATTICE, |color, alpha| {
            art_pixel(card, color, alpha * opacity, dark)
        })
    });
    let task = cx.spawn(async move |cx| {
        let image = baked.await;
        cx.update(|cx| {
            if cx.try_global::<CardArt>().is_some_and(|art| art.key == key) {
                cx.global_mut::<CardArt>().image = image;
                cx.refresh_windows();
            }
        });
    });
    let next = CardArt {
        key,
        image: None,
        _task: task,
    };
    release_card_art(cx);
    cx.set_global(next);
    None
}

/// Lets the art go once no window shows the card.
pub fn release_card_art(cx: &mut App) {
    if cx.has_global::<CardArt>()
        && let Some(image) = cx.remove_global::<CardArt>().image
    {
        cx.drop_image(image, None);
    }
}

fn art_bounds(card: Bounds<Pixels>) -> Bounds<Pixels> {
    let top = card.center().y - px(ART_SIZE / 2.0);
    Bounds::new(
        point(card.left() + px(ART_LEFT), top),
        size(px(ART_SIZE), px(ART_SIZE)),
    )
}

/// The art, to paint under the card's words (`usage-stats-card.css:24-39`).
fn art_layer(image: Arc<RenderImage>, theme: &Theme) -> impl IntoElement + use<> {
    let card = card_color(theme);
    let paint = canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            // The card clips its content, so the clip is the card.
            let bounds = window.content_mask().bounds;
            let corners = Corners::all(px(radius::PORTAL_SIDEBAR_OFFER_RADIUS));
            // A failed upload leaves the plain card showing.
            let _ = window.paint_image(bounds, art_bounds(bounds), corners, image, 0, false);
            let fade = linear_gradient(
                90.0,
                linear_color_stop(card.opacity(0.0), ART_FULL),
                linear_color_stop(card, ART_GONE),
            );
            window.paint_quad(gpui::fill(bounds, fade).corner_radii(corners));
        },
    );
    paint.flex_none().w_full().h_0()
}

fn text_action(
    id: &'static str,
    label: &'static str,
    ink: Hsla,
    theme: &Theme,
    action: UsageCardAction,
    handler: Option<&UsageCardHandler>,
) -> Stateful<Div> {
    let share = colors::PORTAL_SIDEBAR_OFFER_SHARE_INK;
    let hover = token(theme, "portal-sidebar-offer-share-ink", share);
    let quiet = action == UsageCardAction::Decline;
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex_none()
        .text_color(ink)
        .when(!quiet, |el| el.underline())
        .child(label)
        .map(|el| match handler.cloned() {
            Some(handler) => el
                .cursor_pointer()
                .hover(move |s| s.text_color(hover).underline())
                .on_click(move |_, window, cx| handler(action, window, cx)),
            None => el.opacity(theme.opacity_disabled()),
        })
}

/// Renders the card. While an answer is being saved the two answers cannot be clicked.
pub fn render_usage_card(
    saving: bool,
    theme: &Theme,
    handler: &UsageCardHandler,
    cx: &mut App,
) -> AnyElement {
    let title = colors::PORTAL_SIDEBAR_OFFER_TITLE_INK;
    let title_ink = token(theme, "portal-sidebar-offer-title-ink", title);
    let body = colors::PORTAL_SIDEBAR_OFFER_BODY_INK;
    let body_ink = token(theme, "portal-sidebar-offer-body-ink", body);
    let share = colors::PORTAL_SIDEBAR_OFFER_SHARE_INK;
    let share_ink = token(theme, "portal-sidebar-offer-share-ink", share);
    let decline = colors::PORTAL_SIDEBAR_OFFER_DECLINE_INK;
    let decline_ink = token(theme, "portal-sidebar-offer-decline-ink", decline);

    let answers = (!saving).then_some(handler);
    let later = handler.clone();
    let hover = theme.control_hover();
    let close = div()
        .id("usage-card-later")
        .debug_selector(|| "usage-card-later".to_owned())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(CLOSE_SIZE))
        .rounded(px(radius::PORTAL_RADIUS_CONTROL))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .aria_label(strings::REDESIGN_USAGE_STATS_CARD_LATER)
        .on_click(move |_, window, cx| later(UsageCardAction::Later, window, cx))
        .child(icon(Icon::Close, CLOSE_ICON, theme.text_quaternary()));
    let details = handler.clone();
    let words = format!(
        "{} {}",
        strings::REDESIGN_USAGE_STATS_CARD_BODY,
        strings::REDESIGN_USAGE_STATS_CARD_DETAILS
    );
    let link = strings::REDESIGN_USAGE_STATS_CARD_BODY.len() + 1..words.len();
    let underline = HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.0),
            ..Default::default()
        }),
        ..Default::default()
    };
    let text = StyledText::new(words).with_highlights([(link.clone(), underline)]);
    let text = InteractiveText::new("usage-card-details", text).on_click(
        vec![link],
        move |_, window, cx| {
            details(UsageCardAction::Details, window, cx);
        },
    );
    let words = div().text_color(body_ink).child(text);
    let actions = div()
        .flex()
        .flex_wrap()
        .gap_x(px(spacing::PORTAL_SIDEBAR_OFFER_GAP))
        .gap_y(px(spacing::PORTAL_SIDEBAR_OFFER_TEXT_GAP))
        .child(text_action(
            "usage-card-share",
            strings::REDESIGN_USAGE_STATS_CARD_SHARE,
            share_ink,
            theme,
            UsageCardAction::Share,
            answers,
        ))
        .child(text_action(
            "usage-card-decline",
            strings::REDESIGN_USAGE_STATS_CARD_DECLINE,
            decline_ink,
            theme,
            UsageCardAction::Decline,
            answers,
        ));
    let art = card_art(theme, cx);
    div()
        .debug_selector(|| "usage-card".to_owned())
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .overflow_hidden()
        .mx(px(spacing::PORTAL_SIDEBAR_GUTTER))
        .mb(px(spacing::PORTAL_SIDEBAR_GUTTER))
        .p(px(spacing::PORTAL_SIDEBAR_OFFER_PAD))
        .pl(px(spacing::PORTAL_SIDEBAR_INSET))
        .rounded(px(radius::PORTAL_SIDEBAR_OFFER_RADIUS))
        .bg(card_color(theme))
        .when(theme.is_dark(), |el| {
            el.shadow(agent_card_dark_shadows(theme))
        })
        .text_size(px(font_size::PORTAL_TYPE_UI_SIZE))
        .line_height(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
        .when_some(art, |el, image| el.child(art_layer(image, theme)))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .h(px(line_height_px::PORTAL_SIDEBAR_ROW_LINE))
                .text_color(title_ink)
                .font_weight(Theme::weight_medium())
                .child(strings::REDESIGN_USAGE_STATS_CARD_TITLE)
                .child(close.mt(px(-CLOSE_OUT)).mr(px(-CLOSE_OUT))),
        )
        .child(words.mt(px(spacing::PORTAL_SIDEBAR_OFFER_TEXT_GAP)))
        .child(actions.mt(px(spacing::PORTAL_SIDEBAR_OFFER_GAP)))
        .into_any_element()
}

/// Puts `card` under `sidebar` on the same panel, so the list ends above it.
pub fn with_foot_card(sidebar: Div, card: AnyElement, theme: &Theme) -> Div {
    let slot = div().flex_none().w_full().child(card);
    div()
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .child(div().flex_1().min_h_0().w_full().child(sidebar))
        .child(slot.bg(crate::panel_ground::panel_background(theme)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_lightens_the_dark_card_and_darkens_the_light_one() {
        let (dark, light) = ([0.1, 0.1, 0.12], [0.95; 3]);
        let line = [0.2, 0.3, 0.9];
        let lit = art_pixel(dark, line, 0.8, true);
        assert!((0..3).all(|i| lit[i] >= dark[i]) && lit[2] > 0.7);
        let shaded = art_pixel(light, line, 0.8, false);
        assert!((0..3).all(|i| shaded[i] <= light[i]) && shaded[2] > shaded[0]);
        // Black leaves both cards alone.
        assert_eq!(art_pixel(dark, [0.0; 3], 0.8, true), dark);
        let same = art_pixel(light, [0.0; 3], 0.8, false);
        assert!((0..3).all(|i| (same[i] - light[i]).abs() < 0.001));
    }

    #[gpui::test]
    fn one_theme_of_art_is_kept(cx: &mut gpui::TestAppContext) {
        let art = |theme: Theme, cx: &mut gpui::TestAppContext| {
            let first = cx.update(|cx| card_art(&theme, cx));
            assert!(first.is_none(), "the first paint does not wait for the art");
            cx.run_until_parked();
            cx.update(|cx| card_art(&theme, cx)).expect("art is ready")
        };
        let dark = art(Theme::dark(), cx);
        let light = art(Theme::light(), cx);
        assert_eq!(Arc::strong_count(&dark), 1);
        cx.update(release_card_art);
        assert_eq!(Arc::strong_count(&light), 1);
    }
}
