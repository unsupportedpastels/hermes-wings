//! Lays out and paints the visible part of a terminal.

use gpui::{
    App, Bounds, Font, FontStyle, FontWeight, Hsla, Pixels, Point, Rgba, ShapedLine, SharedString,
    Size, StrikethroughStyle, TextAlign, TextRun, UnderlineStyle, Window, fill, outline, point,
    rgba, size,
};
use wings_tokens::generated::{ColorPair, colors};
use wings_tokens::terminal::{CURSOR, NAMED, SELECTION, TEXT};
use wings_ui::Theme;
use wings_ui::scale::{design, px};

use super::boxes;
use super::pane::Pane;
use super::screen::{
    BOLD, Cell, Color, CursorShape, DIM, HIDDEN, INVERSE, ITALIC, STRIKE, Style, UNDERLINE,
};
use super::vt::Reported;

const FONT_SIZE: f32 = 11.0;
const LINE_HEIGHT: f32 = 1.12;
/// Text is lightened or darkened until it stands out this much from what is behind it.
const MIN_CONTRAST: f32 = 4.5;
const DIM_OPACITY: f32 = 0.5;

/// Size of one character cell in `font`.
pub(super) fn cell_size(font: &Font, window: &Window) -> Size<Pixels> {
    let text = window.text_system();
    let id = text.resolve_font(font);
    let font_size = px(FONT_SIZE);
    let width = text.em_advance(id, font_size).unwrap_or(font_size * 0.6);
    let height = text.ascent(id, font_size) + text.descent(id, font_size).abs();
    size(width, px((design(height) * LINE_HEIGHT).round().max(1.0)))
}

/// The theme's terminal colors as packed `0xRRGGBB`.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    text: u32,
    pub(super) surface: Hsla,
    back: u32,
    cursor: Hsla,
    selection: Hsla,
    named: [u32; 16],
}

fn pack(color: Rgba) -> u32 {
    u32::from(color) >> 8
}
fn unpack(rgb: u32) -> Hsla {
    rgba(rgb << 8 | 0xff).into()
}

impl Palette {
    pub(super) fn new(theme: Theme) -> Self {
        let token = "ui-terminal-surface-background";
        let surface = theme.token_color(token, colors::UI_TERMINAL_SURFACE_BACKGROUND);
        let own = |pair: ColorPair| theme.color(pair);
        let packed = |pair: ColorPair| pack(theme.rgba(pair));
        Self {
            text: packed(TEXT),
            surface,
            back: pack(surface.into()),
            cursor: own(CURSOR),
            selection: own(SELECTION),
            named: NAMED.map(packed),
        }
    }
    /// What programs are told when they ask for the terminal's colors.
    pub(super) fn reported(&self) -> Reported {
        Reported {
            fg: self.text,
            bg: self.back,
            cursor: pack(self.cursor.into()),
        }
    }
    fn resolve(&self, color: Color, fallback: u32) -> u32 {
        match color {
            Color::Default => fallback,
            Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
            Color::Indexed(i @ 0..16) => self.named[usize::from(i)],
            Color::Indexed(i @ 16..232) => {
                let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
                let i = i - 16;
                u32::from_be_bytes([0, level(i / 36), level(i / 6 % 6), level(i % 6)])
            }
            Color::Indexed(i) => {
                let v = 8 + 10 * (i - 232);
                u32::from_be_bytes([0, v, v, v])
            }
        }
    }
    /// Text and background for `style`; the background is `None` where it is the surface.
    fn pair(&self, style: Style, reverse: bool) -> (u32, Option<u32>) {
        let mut fg = style.fg;
        if let Color::Indexed(i @ 0..8) = fg
            && style.attrs & BOLD != 0
        {
            fg = Color::Indexed(i + 8);
        }
        let (mut fg, mut bg) = (
            self.resolve(fg, self.text),
            self.resolve(style.bg, self.back),
        );
        let inverse = (style.attrs & INVERSE != 0) != reverse;
        if inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let plain = style.bg == Color::Default && !inverse;
        (ensure_contrast(fg, bg), (!plain).then_some(bg))
    }
}

fn luminance(rgb: u32) -> f32 {
    let [_, r, g, b] = rgb.to_be_bytes();
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

pub(super) fn contrast(a: u32, b: u32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Moves `fg` away from `bg` until it is readable.
pub(super) fn ensure_contrast(fg: u32, bg: u32) -> u32 {
    if contrast(fg, bg) >= MIN_CONTRAST {
        return fg;
    }
    let shift = |lighter: bool| {
        let mut color = fg;
        for _ in 0..24 {
            if contrast(color, bg) >= MIN_CONTRAST {
                break;
            }
            let [_, r, g, b] = color.to_be_bytes();
            let step = |v: u8| {
                let room = if lighter { 255 - v } else { v };
                let by = room.div_ceil(10);
                if lighter { v + by } else { v - by }
            };
            color = u32::from_be_bytes([0, step(r), step(g), step(b)]);
        }
        color
    };
    let darker_first = luminance(fg) < luminance(bg);
    let first = shift(!darker_first);
    if contrast(first, bg) >= MIN_CONTRAST {
        return first;
    }
    let second = shift(darker_first);
    if contrast(second, bg) > contrast(first, bg) {
        second
    } else {
        first
    }
}

/// Everything to paint for one frame.
pub(super) struct Frame {
    fills: Vec<(Bounds<Pixels>, Hsla)>,
    texts: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<(Bounds<Pixels>, Hsla, bool)>,
    height: Pixels,
}

fn face(base: &Font, style: Style) -> Font {
    let mut face = base.clone();
    if style.attrs & BOLD != 0 {
        face.weight = FontWeight::BOLD;
    }
    if style.attrs & ITALIC != 0 {
        face.style = FontStyle::Italic;
    }
    face
}

fn run(base: &Font, text: &str, style: Style, color: Hsla, underline: bool) -> TextRun {
    let line = underline || style.attrs & UNDERLINE != 0;
    TextRun {
        len: text.len(),
        font: face(base, style),
        color,
        background_color: None,
        underline: line.then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(color),
            wavy: false,
        }),
        strikethrough: (style.attrs & STRIKE != 0).then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        }),
    }
}

/// Text collected until the style changes or a character needs its own place.
struct Segment {
    text: String,
    style: Style,
    ink: Hsla,
    at: usize,
    underline: bool,
}

/// Whether the segment has a line that would show under a space added to it.
fn is_lined(s: &Segment) -> bool {
    s.underline || s.style.attrs & (UNDERLINE | STRIKE) != 0
}

pub(super) fn layout(pane: &Pane, bounds: Bounds<Pixels>, window: &Window) -> Frame {
    let (cell, palette) = (pane.cell, pane.palette);
    let font = &pane.font;
    let screen = &pane.vt.screen;
    let (cols, rows) = screen.size();
    let mut frame = Frame {
        fills: Vec::new(),
        texts: Vec::new(),
        cursor: None,
        height: cell.height,
    };
    let corner = |x: usize, y: usize| {
        point(
            bounds.left() + cell.width * x as f32,
            bounds.top() + cell.height * y as f32,
        )
    };
    let span = |x: usize, y: usize, n: usize| Bounds {
        origin: corner(x, y),
        size: size(cell.width * n as f32, cell.height),
    };
    let top = pane.top_line();
    let reverse = screen.modes.reverse;
    let shape = |text: String, runs: &[TextRun], force: Option<Pixels>| {
        let system = window.text_system();
        system.shape_line(SharedString::from(text), px(FONT_SIZE), runs, force)
    };
    for y in 0..rows {
        let number = top + y;
        let Some(row) = screen.line(number) else {
            continue;
        };
        let selected = pane.selected_columns(number, cols);
        let hovered = pane.hovered_columns(number);
        let mut segment: Option<Segment> = None;
        let mut texts = Vec::new();
        let mut finish = |segment: &mut Option<Segment>| {
            if let Some(s) = segment.take()
                && !s.text.trim_end().is_empty()
            {
                let run = run(font, &s.text, s.style, s.ink, s.underline);
                texts.push((corner(s.at, y), shape(s.text, &[run], Some(cell.width))));
            }
        };
        for (x, c) in row.cells.iter().enumerate().take(cols) {
            let (fg, bg) = palette.pair(c.style, reverse);
            if let Some(bg) = bg {
                push_fill(&mut frame.fills, span(x, y, 1), unpack(bg));
            }
            let mut ink = unpack(fg);
            if c.style.attrs & DIM != 0 {
                ink = ink.opacity(DIM_OPACITY);
            }
            let underline = hovered.as_ref().is_some_and(|r| r.contains(&x));
            let lined = underline || c.style.attrs & (UNDERLINE | STRIKE) != 0;
            if c.width == 0 || c.style.attrs & HIDDEN != 0 || (c.c == ' ' && !lined) {
                match segment.as_mut() {
                    // Spaces inside a run keep the words around them in one shape.
                    Some(s) if c.width == 1 && !is_lined(s) => s.text.push(' '),
                    _ => finish(&mut segment),
                }
                continue;
            }
            if let Some(shapes) = boxes::shapes(c.c, cell.width.into(), cell.height.into()) {
                finish(&mut segment);
                for (l, t, r, b) in shapes {
                    let at = corner(x, y);
                    let from = point(at.x + cell.width * l, at.y + cell.height * t);
                    let to = point(at.x + cell.width * r, at.y + cell.height * b);
                    frame.fills.push((Bounds::from_corners(from, to), ink));
                }
                continue;
            }
            if !is_plain(c) {
                finish(&mut segment);
                let mut text = String::new();
                c.push_to(&mut text);
                let run = run(font, &text, c.style, ink, underline);
                frame.texts.push((corner(x, y), shape(text, &[run], None)));
                continue;
            }
            let same = segment
                .as_ref()
                .is_some_and(|s| s.style == c.style && s.ink == ink && s.underline == underline);
            if !same {
                finish(&mut segment);
            }
            let open = segment.get_or_insert_with(|| Segment {
                text: String::new(),
                style: c.style,
                ink,
                at: x,
                underline,
            });
            open.text.push(c.c);
        }
        finish(&mut segment);
        drop(finish);
        frame.texts.append(&mut texts);
        if let Some(range) = selected {
            let bounds = span(range.start, y, range.len());
            frame.fills.push((bounds, palette.selection));
        }
    }
    if let Some((x, y, solid)) = pane.cursor_cell() {
        let mut at = span(x, y, pane.cursor_width());
        match screen.modes.shape {
            CursorShape::Block => {}
            CursorShape::Underline => {
                at.origin.y += at.size.height - px(2.0);
                at.size.height = px(2.0);
            }
            CursorShape::Bar => at.size.width = px(1.0),
        }
        let block = screen.modes.shape == CursorShape::Block;
        frame.cursor = Some((at, palette.cursor, solid || !block));
        if solid && block {
            // The character under a solid cursor shows in the surface color.
            let line = screen.line(screen.screen_line() + y);
            if let Some(c) = line.and_then(|r| r.cells.get(x)).filter(|c| c.c != ' ') {
                let mut text = String::new();
                c.push_to(&mut text);
                let run = run(font, &text, c.style, palette.surface, false);
                frame.texts.push((corner(x, y), shape(text, &[run], None)));
            }
        }
    }
    if let Some((x, y, text)) = pane.composing() {
        // Text still being composed is shown where it will land.
        let run = TextRun {
            background_color: Some(palette.surface),
            ..run(font, text, Style::default(), unpack(palette.text), true)
        };
        frame
            .texts
            .push((corner(x, y), shape(text.to_owned(), &[run], None)));
    }
    frame
}

fn is_plain(c: &Cell) -> bool {
    c.width == 1 && c.marks[0] == '\0' && (c.c.is_ascii() || c.c.is_alphabetic())
}

/// Adds a cell's background, extending the one before it when they touch.
fn push_fill(fills: &mut Vec<(Bounds<Pixels>, Hsla)>, cell: Bounds<Pixels>, color: Hsla) {
    if let Some((last, same)) = fills.last_mut()
        && *same == color
        && last.top() == cell.top()
        && last.size.height == cell.size.height
        && (last.right() - cell.left()).abs() < px(0.01)
    {
        last.size.width += cell.size.width;
        return;
    }
    fills.push((cell, color));
}

pub(super) fn paint(frame: Frame, window: &mut Window, cx: &mut App) {
    for (bounds, color) in frame.fills {
        window.paint_quad(fill(bounds, color));
    }
    if let Some((bounds, color, solid)) = frame.cursor {
        window.paint_quad(if solid {
            fill(bounds, color)
        } else {
            outline(bounds, color, gpui::BorderStyle::Solid)
        });
    }
    for (origin, line) in frame.texts {
        let _ = line.paint_background(origin, frame.height, TextAlign::Left, None, window, cx);
        let _ = line.paint(origin, frame.height, TextAlign::Left, None, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_text_is_readable_on_both_themes() {
        for back in [0x0e0e1b, 0xf9f9f9, 0xcd3131, 0x808080] {
            for fg in [
                0x000000, 0xffffff, 0x0dbc79, 0xe5e510, 0x0000ff, 0x777777, back,
            ] {
                let got = ensure_contrast(fg, back);
                assert!(
                    contrast(got, back) >= 4.4,
                    "{fg:06x} on {back:06x} -> {got:06x}"
                );
            }
        }
        assert_eq!(ensure_contrast(0xffffff, 0x000000), 0xffffff);
    }
}
