//! File-preview empty states (large, binary, missing, unsupported, failed).
//!
//! Matches `PreviewEmptyState` and `PreviewCubeIcon` in `preview-file.tsx:78-174`.

use gpui::{
    BoxShadow, Div, FocusHandle, FontWeight, Hsla, InteractiveElement, KeyDownEvent, LineJoin,
    ParentElement, PathBuilder, PathStyle, Role, SharedString, Stateful,
    StatefulInteractiveElement, StrokeOptions, Styled, Window, canvas, div, point,
    prelude::FluentBuilder,
};
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use super::super::{Cx, Ws};
use super::edit_view::focus_ring_shadows;

const CUBE_PX: f32 = 64.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Neutral,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Palette {
    pub(super) cube: Hsla,
    pub(super) border: Hsla,
    pub(super) bg: Hsla,
    pub(super) bg_hover: Hsla,
    pub(super) text: Hsla,
}

pub(super) fn palette(tone: Tone, theme: &Theme) -> Palette {
    match tone {
        Tone::Neutral => Palette {
            cube: theme.text_tertiary().opacity(0.35),
            border: theme.border_control(),
            bg: theme.stage(),
            bg_hover: theme.control_hover(),
            text: theme.text_primary(),
        },
        Tone::Warning => {
            let warn = theme.status_warning();
            Palette {
                cube: warn.opacity(0.70),
                border: warn.opacity(0.40),
                bg: warn.opacity(0.10),
                bg_hover: warn.opacity(0.15),
                text: warn,
            }
        }
    }
}

pub(super) struct Action<'a> {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) focus: Option<&'a FocusHandle>,
    pub(super) run: fn(&mut Ws, &mut Window, &mut Cx<'_>),
}

pub(super) fn render(
    title: &'static str,
    body: Option<SharedString>,
    tone: Tone,
    action: Option<Action<'_>>,
    theme: &Theme,
    cx: &Cx<'_>,
) -> Div {
    let pal = palette(tone, theme);
    let text = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(14.0))
                .line_height(px(20.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary())
                .child(title),
        )
        .when_some(body, |el, msg| {
            el.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(19.5))
                    .text_color(theme.text_tertiary())
                    .text_center()
                    .child(msg),
            )
        });
    div()
        .debug_selector(|| "file-preview-notice".to_owned())
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.stage())
        .px(px(32.0))
        .py(px(40.0))
        .text_center()
        .child(
            div()
                .w_full()
                .max_w(px(384.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(20.0))
                .child(cube_icon(pal.cube))
                .child(text)
                .when_some(action, |el, act| {
                    el.child(primary_button(act, pal, theme, cx))
                }),
        )
}

fn cube_icon(ink: Hsla) -> Div {
    let paint = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let ox = design(bounds.origin.x);
            let oy = design(bounds.origin.y);
            let pt = |x: f32, y: f32| point(px(ox + x), px(oy + y));

            let mut outer = stroked(1.25, true);
            outer.move_to(pt(32.0, 5.0));
            outer.line_to(pt(56.0, 18.5));
            outer.line_to(pt(56.0, 45.5));
            outer.line_to(pt(32.0, 59.0));
            outer.line_to(pt(8.0, 45.5));
            outer.line_to(pt(8.0, 18.5));
            outer.close();
            if let Ok(path) = outer.build() {
                window.paint_path(path, ink);
            }

            let mut inner = stroked(1.25, true);
            inner.move_to(pt(8.0, 18.5));
            inner.line_to(pt(32.0, 32.0));
            inner.line_to(pt(56.0, 18.5));
            inner.move_to(pt(32.0, 32.0));
            inner.line_to(pt(32.0, 59.0));
            if let Ok(path) = inner.build() {
                window.paint_path(path, ink);
            }

            let mut seam = stroked(0.9, false);
            seam.move_to(pt(20.0, 11.75));
            seam.line_to(pt(44.0, 25.25));
            if let Ok(path) = seam.build() {
                window.paint_path(path, ink.opacity(0.45));
            }
        },
    )
    .size_full();
    div()
        .debug_selector(|| "file-preview-cube".to_owned())
        .flex_none()
        .size(px(CUBE_PX))
        .child(paint)
}

fn stroked(width: f32, round_join: bool) -> PathBuilder {
    let mut builder = PathBuilder::stroke(px(width));
    if round_join {
        builder.style = PathStyle::Stroke(StrokeOptions {
            line_width: width,
            line_join: LineJoin::Round,
            ..Default::default()
        });
    }
    builder
}

fn primary_button(act: Action<'_>, pal: Palette, theme: &Theme, cx: &Cx<'_>) -> Stateful<Div> {
    let id = act.id;
    let label = act.label;
    let run = act.run;
    let rest_shadow = vec![BoxShadow {
        color: theme
            .token_color("portal-raw-black", colors::PORTAL_RAW_BLACK)
            .opacity(0.05),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(1.0),
        spread_radius: px(0.0),
        inset: false,
    }];
    let mut focus_shadow = focus_ring_shadows(theme);
    focus_shadow.extend(rest_shadow.clone());
    let weak_click = cx.weak_entity();
    let weak_key = cx.weak_entity();
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0)
        .when_some(act.focus, |el, handle| el.track_focus(handle))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(pal.border)
        .bg(pal.bg)
        .px(px(14.0))
        .py(px(6.0))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(pal.text)
        .shadow(rest_shadow)
        .cursor_pointer()
        .hover(move |st| st.bg(pal.bg_hover))
        .focus_visible(move |st| st.shadow(focus_shadow.clone()))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let _ = weak_click.update(cx, |ws, cx| run(ws, window, cx));
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let m = ev.keystroke.modifiers;
            if !m.modified() && matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                let _ = weak_key.update(cx, |ws, cx| run(ws, window, cx));
            }
        })
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_palette_matches_main_in_light_and_dark() {
        for theme in [Theme::light(), Theme::dark()] {
            let warn = theme.status_warning();
            let pal = palette(Tone::Warning, &theme);
            assert_eq!(pal.cube, warn.opacity(0.70));
            assert_eq!(pal.border, warn.opacity(0.40));
            assert_eq!(pal.bg, warn.opacity(0.10));
            assert_eq!(pal.bg_hover, warn.opacity(0.15));
            assert_eq!(pal.text, warn);
            assert_ne!(pal.bg, pal.bg_hover);
            assert_ne!(pal.text, theme.text_primary());
            let neutral = palette(Tone::Neutral, &theme);
            assert_eq!(neutral.cube, theme.text_tertiary().opacity(0.35));
            assert_eq!(neutral.text, theme.text_primary());
            assert_eq!(neutral.bg_hover, theme.control_hover());
            let ring = focus_ring_shadows(&theme);
            assert_eq!(ring.len(), 2);
            assert_eq!(ring[0].color, theme.focus_ring());
            assert_eq!(ring[1].color, theme.stage());
            assert!(ring[0].spread_radius > ring[1].spread_radius);
        }
    }
}
