//! The picture a tool makes: a drawing while it is made, then the picture in the same frame
//! (`components/chat/generated-image-result.tsx`, `image-generation-placeholder.tsx`).

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};
use wings_ui::scale::{design, px};

use gpui::{
    Animation, AnimationExt, AnyElement, App, AvailableSpace, Bounds, DecorationRun, Div, Element,
    ElementId, GlobalElementId, Hsla, InspectorElementId, InteractiveElement, IntoElement,
    LayoutId, ObjectFit, ParentElement, Pixels, Rgba, SharedString, StatefulInteractiveElement,
    Style, Styled, StyledImage, TextAlign, Window, canvas, div, fill, img, linear_color_stop,
    linear_gradient, point, prelude::FluentBuilder, size,
};
use wings_i18n::generated::strings as s;
use wings_tokens::generated::{ColorPair, colors, radius, spacing};
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use crate::markdown_render::media::{resolve_inline_image, resolved_image_action};
use crate::model::{ActionHandler, TranscriptAction, TranscriptState, on_click_action};

/// `--image-preview-height`: 48% of the window, between 14rem and 26.25rem.
const HEIGHT_SHARE: f32 = 0.48;
const HEIGHT_PX: (f32, f32) = (224.0, 420.0);
/// Space above the frame.
const TOP_PX: f32 = 6.0;
const FADE: Duration = Duration::from_millis(500);
const FPS: f32 = 15.0;
/// One turn of the clock that drives the drawing.
const CLOCK: Duration = Duration::from_secs(3_600);
/// Drawings that move at once; the others hold still.
const MAX_MOVING: usize = 2;
/// A drawing not painted for this long has left the screen.
const GONE: Duration = Duration::from_millis(1_000);
const RAMP: [char; 12] = [' ', '.', ',', ':', ';', '-', '=', '+', '*', '#', '%', '@'];

/// The picture of an `image_generate` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Width and height: measured when `measured`, else a shape the call asked for.
    pub shape: (u32, u32),
    pub measured: bool,
    /// Where the finished picture is, or `None` while it is made.
    pub source: Option<String>,
    /// Its key into `TranscriptState::attachment_images`.
    pub image_id: String,
    /// It could not be loaded.
    pub failed: bool,
}

/// The shape for `aspect_ratio`, which is a hint and not a promise.
pub fn hinted_shape(aspect_ratio: Option<&str>) -> (u32, u32) {
    match aspect_ratio.map(|a| a.trim().to_lowercase()).as_deref() {
        Some("square") => (1, 1),
        Some("portrait") => (9, 16),
        _ => (16, 9),
    }
}

impl Picture {
    /// The frame for `room` px of width in a window `window_h` px high.
    fn frame(&self, room: f32, window_h: f32) -> (f32, f32) {
        let ratio = self.shape.0.max(1) as f32 / self.shape.1.max(1) as f32;
        let tall = (window_h * HEIGHT_SHARE).clamp(HEIGHT_PX.0, HEIGHT_PX.1);
        let own = if self.measured {
            self.shape.0 as f32
        } else {
            f32::INFINITY
        };
        let width = (tall * ratio)
            .min(spacing::IMAGE_PREVIEW_MAX_WIDTH)
            .min(own)
            .min(room);
        (width, width / ratio)
    }
}

type Build = Box<dyn FnOnce(&Window) -> AnyElement>;

/// Gives its child the frame of `picture`, as wide as there is room for.
struct Frame {
    picture: Picture,
    build: Option<Build>,
}

impl Element for Frame {
    type RequestLayoutState = Option<AnyElement>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Option<AnyElement>) {
        let picture = self.picture.clone();
        let window_h = design(window.viewport_size().height);
        let id = window.request_measured_layout(Style::default(), move |_, available, _, _| {
            let room = match available.width {
                AvailableSpace::Definite(room) => design(room),
                AvailableSpace::MinContent => 0.0,
                AvailableSpace::MaxContent => f32::INFINITY,
            };
            let (w, h) = picture.frame(room, window_h);
            size(px(w), px(h))
        });
        (id, self.build.take().map(|build| build(window)))
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (w, h) = self.picture.frame(
            design(bounds.size.width),
            design(window.viewport_size().height),
        );
        let room = size(px(w), px(h)).map(AvailableSpace::Definite);
        if let Some(child) = child {
            child.prepaint_as_root(bounds.origin, room, window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut Option<AnyElement>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = child {
            child.paint(window, cx);
        }
    }
}

thread_local! {
    /// The drawings that move, and when each was last painted.
    static MOVING: RefCell<Vec<(String, Instant)>> = const { RefCell::new(Vec::new()) };
    /// Where the drawing stands while the window is in the background.
    static STILL_AT: Cell<f32> = const { Cell::new(0.0) };
}

/// Notes that the drawing `id` is on screen. Returns `true` when it may move.
fn may_move(id: &str, now: Instant) -> bool {
    MOVING.with_borrow_mut(|moving| {
        moving.retain(|(_, seen)| now.duration_since(*seen) < GONE);
        if let Some(entry) = moving.iter_mut().find(|(known, _)| known == id) {
            entry.1 = now;
            return true;
        }
        let free = moving.len() < MAX_MOVING;
        if free {
            moving.push((id.to_owned(), now));
        }
        free
    })
}

/// `true` when the drawing `id` was on screen a moment ago.
fn was_drawn(id: &str, now: Instant) -> bool {
    MOVING.with_borrow(|moving| {
        let mut all = moving.iter();
        all.any(|(known, seen)| known == id && now.duration_since(*seen) < GONE)
    })
}

fn smoothstep(from: f32, to: f32, v: f32) -> f32 {
    let t = ((v - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash2(x: f32, y: f32) -> f32 {
    let n = (f64::from(x) * 127.1 + f64::from(y) * 311.7).sin() * 43_758.545_3;
    (n - n.floor()) as f32
}

fn noise2(x: f32, y: f32) -> f32 {
    let (xi, yi) = (x.floor(), y.floor());
    let (xf, yf) = (x - xi, y - yi);
    let (u, v) = (xf * xf * (3.0 - 2.0 * xf), yf * yf * (3.0 - 2.0 * yf));
    let (a, b) = (hash2(xi, yi), hash2(xi + 1.0, yi));
    let (c, d) = (hash2(xi, yi + 1.0), hash2(xi + 1.0, yi + 1.0));
    a + (b - a) * u + (c - a) * v + (a - b - c + d) * u * v
}

fn fbm(x: f32, y: f32) -> f32 {
    let (mut value, mut amplitude, mut frequency) = (0.0, 0.5, 1.0);
    for _ in 0..4 {
        value += amplitude * noise2(x * frequency, y * frequency);
        frequency *= 2.04;
        amplitude *= 0.52;
    }
    value
}

/// How far the drawing has come at `time`: it clears up, then dissolves again.
fn denoise_at(time: f32) -> f32 {
    let cycle = (time * 0.028).fract();
    if cycle < 0.82 {
        smoothstep(0.02, 0.82, cycle)
    } else {
        1.0 - smoothstep(0.82, 1.0, cycle)
    }
}

/// One letter of the drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Letter {
    glyph: usize,
    offset: (f32, f32),
    alpha: f32,
    /// Share of the accent in its color, and which accent.
    tint: f32,
    warm: f32,
    bright: bool,
}

/// The letter in cell (`col`, `row`), whose middle is at (`x`, `y`) of a `w` by `h` frame.
fn letter(
    (col, row): (f32, f32),
    (x, y): (f32, f32),
    (w, h): (f32, f32),
    time: f32,
) -> Option<Letter> {
    let short = w.min(h);
    let denoise = denoise_at(time);
    let step = (time * 1.15).floor();
    let blend = smoothstep(0.0, 1.0, time * 1.15 - step);
    let sx = (x - (0.53 + (time * 0.055).sin() * 0.02) * w) / short;
    let sy = (y - (0.5 + (time * 0.048).cos() * 0.02) * h) / short;
    let (dx, dy) = (sx * 1.2, sy * 0.95);
    let (radius, angle) = (dx.hypot(dy), dy.atan2(dx));
    let near = |v: f32, spread: f32| (-(v * v) / spread).exp();
    let ring = 0.28 + (angle * 5.0 + time * 0.16).sin() * 0.035;
    let bloom = near(radius, 0.075) * 0.72 + near(radius - ring, 0.0028) * 0.8;
    let wave = (angle * 3.0 + radius * 17.0 - time * 0.17).sin() * 0.5 + 0.5;
    let contour = near(wave - radius, 0.016) * 0.38;
    let stem = (-((sx + 0.05).powi(2) / 0.004 + (sy - 0.25).powi(2) / 0.08)).exp() * 0.46;
    let latent = (bloom + contour + stem).clamp(0.0, 1.0);
    let between = |a: f32, b: f32| a + (b - a) * blend;
    let grain = between(
        hash2(col + step * 19.0, row - step * 11.0),
        hash2(col + (step + 1.0) * 19.0, row - (step + 1.0) * 11.0),
    );
    let living = fbm(col * 0.12 + time * 0.024, row * 0.12 - time * 0.018);
    let front = near(radius - denoise * 0.62, 0.006);
    let signal = (grain * (1.0 - denoise)
        + latent * denoise
        + (living - 0.45) * (0.45 - denoise * 0.26)
        + front * 0.3)
        .clamp(0.0, 1.0);
    let dropout = between(
        hash2(col - step * 7.0, row + step * 13.0),
        hash2(col - (step + 1.0) * 7.0, row + (step + 1.0) * 13.0),
    );
    let glyph = ((signal * 11.0) as usize).min(RAMP.len() - 1);
    if dropout > 0.35 + signal * 0.68 || glyph == 0 {
        return None;
    }
    let jitter = (1.0 - denoise) * 1.35 + (1.0 - latent) * 0.45;
    let veil_r = (w * 0.53 - x).hypot(h * 0.5 - y) / (short * (0.35 + denoise * 0.3));
    let veil = if veil_r < 0.52 {
        let start = 0.08 + denoise * 0.12;
        start + (0.05 - start) * (veil_r / 0.52)
    } else {
        0.05 * (1.0 - (veil_r - 0.52) / 0.48).max(0.0)
    };
    Some(Letter {
        glyph,
        offset: (
            (noise2(col * 0.31, row * 0.31 + time * 0.09) - 0.5) * jitter,
            (noise2(col * 0.27 - time * 0.085, row * 0.27) - 0.5) * jitter,
        ),
        alpha: (0.12 + signal * 0.68 + front * 0.16).clamp(0.0, 0.86) * (1.0 - veil),
        tint: (latent * 0.7 + front * 0.4).clamp(0.0, 1.0),
        warm: hash2(col, row),
        bright: signal > 0.58 && denoise > 0.34,
    })
}

fn mix(a: Rgba, b: Rgba, share: f32) -> Rgba {
    let of = |a: f32, b: f32| a + (b - a) * share;
    Rgba {
        r: of(a.r, b.r),
        g: of(a.g, b.g),
        b: of(a.b, b.b),
        a: 1.0,
    }
}

#[derive(Clone, Copy)]
struct Inks {
    card: Rgba,
    muted: Rgba,
    text: Rgba,
    primary: Rgba,
    ring: Rgba,
}

impl Inks {
    fn of(theme: &Theme) -> Self {
        let get = |name: &str, pair: ColorPair| theme.token_rgba(name, pair);
        Self {
            card: get("dt-card", colors::DT_CARD),
            muted: get("dt-muted", colors::DT_MUTED),
            text: get("foreground", colors::FOREGROUND),
            primary: get("dt-primary", colors::DT_PRIMARY),
            ring: get("dt-ring", colors::DT_RING),
        }
    }
}

fn paint_drawing(bounds: Bounds<Pixels>, inks: Inks, time: f32, window: &mut Window, cx: &mut App) {
    let (w, h) = (design(bounds.size.width), design(bounds.size.height));
    let from: Hsla = mix(inks.card, inks.primary, 0.08).into();
    let to: Hsla = mix(inks.muted, inks.ring, 0.12).into();
    let ground = linear_gradient(
        135.0,
        linear_color_stop(from, 0.0),
        linear_color_stop(to, 1.0),
    );
    window.paint_quad(fill(bounds, ground).corner_radii(px(radius::RADIUS_2XL)));
    let font_px = (w / 58.0).clamp(8.0, 13.0);
    let (cell_w, cell_h) = (font_px * 0.78, font_px * 1.28);
    let mut style = window.text_style();
    style.font_family = FONT_MONO.into();
    let text = window.text_system().clone();
    let glyphs = RAMP.map(|c| {
        let run = style.to_run(c.len_utf8());
        text.layout_line(c.to_string(), px(font_px), &[run], None)
    });
    let (cols, rows) = ((w / cell_w).ceil() as i32, (h / cell_h).ceil() as i32);
    for row in -1..=rows + 1 {
        for col in -1..=cols + 1 {
            let at = (col as f32, row as f32);
            let middle = ((at.0 + 0.5) * cell_w, (at.1 + 0.5) * cell_h);
            let Some(l) = letter(at, middle, (w, h), time) else {
                continue;
            };
            let glyph = &glyphs[l.glyph];
            let mut draw = |dx: f32, dy: f32, ink: Rgba, alpha: f32| {
                let x = middle.0 + l.offset.0 + dx - design(glyph.width) / 2.0;
                let y = middle.1 + l.offset.1 + dy - cell_h / 2.0;
                let run = DecorationRun {
                    len: RAMP[l.glyph].len_utf8() as u32,
                    color: Hsla::from(ink).opacity(alpha),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let at = bounds.origin + point(px(x), px(y));
                let _ = glyph.paint(at, px(cell_h), TextAlign::Left, None, &[run], window, cx);
            };
            if l.bright {
                draw(0.75, -0.45, inks.ring, l.alpha * 0.2);
                draw(-0.75, 0.45, inks.primary, l.alpha * 0.18);
            }
            let warm = mix(inks.primary, inks.ring, l.warm);
            draw(0.0, 0.0, mix(inks.text, warm, l.tint), l.alpha);
        }
    }
}

fn drawing(time: f32, inks: Inks) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let mask = gpui::ContentMask { bounds };
            window.with_content_mask(Some(mask), |window| {
                paint_drawing(bounds, inks, time, window, cx);
            });
        },
    )
    .size_full()
}

/// The drawing, which moves on the shared clock while visible and in front.
fn moving(id: &str, inks: Inks, window: &Window) -> AnyElement {
    if !may_move(id, Instant::now()) || !window.is_window_active() {
        return drawing(STILL_AT.get(), inks).into_any_element();
    }
    let step = Duration::from_secs_f64(1.0 / f64::from(FPS));
    wings_ui::anim::stepped(CLOCK, step, None, move |delta| {
        let time = delta * CLOCK.as_secs_f32();
        STILL_AT.set(time);
        div()
            .size_full()
            .child(drawing(time, inks))
            .into_any_element()
    })
}

/// The last part of a path or address, for the link to a picture that did not load.
fn file_name(source: &str) -> &str {
    let path = source.split(['?', '#']).next().unwrap_or(source);
    let name = path.rsplit(['/', '\\']).find(|part| !part.is_empty());
    name.unwrap_or(source)
}

fn link(id: &str, source: &str, picture: &Picture, theme: &Theme, handler: &ActionHandler) -> Div {
    let action = if crate::markdown::ext::is_served_image(source) {
        TranscriptAction::OpenUrl(source.to_owned())
    } else {
        TranscriptAction::OpenAttachment(picture.image_id.clone())
    };
    let name = if source.starts_with("data:") {
        ""
    } else {
        file_name(source)
    };
    let label = format!("{}: {name}", s::DESKTOP_OPEN_IMAGE);
    let link = div()
        .id(ElementId::Name(format!("{id}-link").into()))
        .debug_selector(|| "transcript-picture-link".to_owned())
        .min_w_0()
        .truncate()
        .text_color(theme.primary())
        .cursor_pointer()
        .hover(Styled::underline)
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .on_click(on_click_action(handler, action))
        .child(SharedString::from(label));
    div().flex().min_w_0().max_w_full().child(link)
}

/// Draws the picture of the tool call `call`.
pub(crate) fn render(
    call: &str,
    picture: &Picture,
    state: &TranscriptState,
    theme: &Theme,
    handler: &ActionHandler,
) -> Div {
    let id = format!("picture-{call}");
    let source = picture.source.as_deref();
    let cached = state.attachment_images.get(&picture.image_id);
    let key = cached.map(|_| picture.image_id.as_str()).or(source);
    let resolved = key.and_then(|key| resolve_inline_image(key, state));
    let frame = |build: Build| Frame {
        picture: picture.clone(),
        build: Some(build),
    };
    let (Some(source), Some(found)) = (source, resolved) else {
        if let Some(source) = source.filter(|_| picture.failed) {
            let fallback = link(&id, source, picture, theme, handler);
            return div()
                .flex()
                .min_w_0()
                .max_w_full()
                .child(crate::image_slots::track_slot(
                    &picture.image_id,
                    fallback.into_any_element(),
                ));
        }
        let inks = Inks::of(theme);
        let drawing = frame(Box::new(move |window| moving(&id, inks, window)));
        return div()
            .w_full()
            .pt(px(TOP_PX))
            .debug_selector(|| "transcript-picture-pending".to_owned())
            .child(crate::image_slots::track_slot(
                &picture.image_id,
                drawing.into_any_element(),
            ));
    };
    let label = s::ASSISTANT_TOOL_TITLES_IMAGE_GENERATE_DONE;
    let action = resolved_image_action(source, Some(&picture.image_id));
    let save = crate::image_save::save_button(&id, source, label, theme, handler);
    let fresh = was_drawn(&id, Instant::now());
    // The frame's corners reach the picture only when it fills the frame.
    let ratio = |(w, h): (u32, u32)| w.max(1) as f32 / h.max(1) as f32;
    let fills = |dims| (ratio(dims) / ratio(picture.shape) - 1.0).abs() < 0.02;
    let fills = found.dims.is_some_and(fills);
    let image = img(found.source.into_source())
        .object_fit(ObjectFit::Contain)
        .when(fills, |el| el.rounded(px(radius::RADIUS_2XL)))
        .size_full();
    // It takes the place of its drawing softly; one from the history is simply there.
    let image = if fresh {
        let fade = Animation::new(FADE).with_easing(gpui::ease_out_quint());
        let anim = ElementId::Name(format!("{id}-fade").into());
        div()
            .size_full()
            .child(image)
            .with_animation(anim, fade, Styled::opacity)
            .into_any_element()
    } else {
        image.into_any_element()
    };
    let area = div()
        .id(ElementId::Name(format!("{id}-area").into()))
        .debug_selector(|| "transcript-picture".to_owned())
        .group(crate::image_save::IMAGE_GROUP)
        .relative()
        .size_full()
        .rounded(px(radius::RADIUS_2XL))
        .overflow_hidden()
        .on_mouse_down(gpui::MouseButton::Left, crate::model::stop_selection_press)
        .when_some(action, |el, action| {
            el.cursor_pointer()
                .on_click(on_click_action(handler, action))
        })
        .child(image)
        .children(save);
    let area = if cached.is_some() {
        crate::markdown::ext::with_cached_image_menu(area, &picture.image_id, label, handler)
    } else {
        let menu = crate::markdown::ext::IMAGE_MENU_ACTION;
        crate::markdown::ext::with_image_menu(area, source, label, handler, menu)
    };
    div()
        .w_full()
        .pt(px(TOP_PX))
        .child(crate::image_slots::track_slot(
            &picture.image_id,
            frame(Box::new(move |_| area.into_any_element())).into_any_element(),
        ))
}

#[cfg(test)]
#[path = "picture_tests.rs"]
mod tests;
