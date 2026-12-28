//! Bounded XML/SVG writer, theme-derived diagram palette, and geometric edge markers.
//!
//! All colors derive strictly from `wings_ui::Theme` and `wings_tokens::generated::colors`
//! (zero hardcoded hex literals). Tags are written via [`XmlBuf::open`].

use std::fmt::Write;

use gpui::Rgba;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::theme::{FONT_BODY, FONT_MONO};

use super::layout::LayoutRect;
use super::model::{DiagramError, EdgeMarker, split_label_lines};

/// Single sRGB color formatted as `rgb(r,g,b)` plus optional opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvgColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl SvgColor {
    pub(crate) fn from_rgba(c: Rgba) -> Self {
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Self {
            r: to_u8(c.r),
            g: to_u8(c.g),
            b: to_u8(c.b),
            a: c.a.clamp(0.0, 1.0),
        }
    }

    pub(crate) fn over(self, bg: Self) -> Self {
        let a = self.a;
        let inv = 1.0 - a;
        Self {
            r: (f32::from(self.r) * a + f32::from(bg.r) * inv).round() as u8,
            g: (f32::from(self.g) * a + f32::from(bg.g) * inv).round() as u8,
            b: (f32::from(self.b) * a + f32::from(bg.b) * inv).round() as u8,
            a: 1.0,
        }
    }

    pub(crate) fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Self {
            r: (f32::from(self.r) * inv + f32::from(other.r) * t).round() as u8,
            g: (f32::from(self.g) * inv + f32::from(other.g) * t).round() as u8,
            b: (f32::from(self.b) * inv + f32::from(other.b) * t).round() as u8,
            a: (self.a * inv + other.a * t).clamp(0.0, 1.0),
        }
    }

    pub(crate) const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// Approximate WCAG relative luminance (`0.0` dark .. `1.0` light).
    pub(crate) fn luminance(self) -> f32 {
        let lin = |u: u8| {
            let s = f32::from(u) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    pub(crate) fn rgb_css(self) -> String {
        format!("rgb({},{},{})", self.r, self.g, self.b)
    }
}

/// Complete diagram palette mirroring Hermes Desktop's 9 runtime tokens plus
/// categorical series colors derived exclusively from `wings_ui::Theme`.
#[derive(Clone, Debug)]
pub struct DiagramPalette {
    pub bg: SvgColor,
    pub fg: SvgColor,
    pub muted: SvgColor,
    pub line: SvgColor,
    pub surface: SvgColor,
    pub surface_alt: SvgColor,
    pub border: SvgColor,
    pub accent: SvgColor,
    pub critical: SvgColor,
    pub series: [SvgColor; 8],
    pub font_sans: &'static str,
    pub font_mono: &'static str,
}

impl DiagramPalette {
    /// Resolves all diagram colors from `theme` tokens.
    pub fn from_theme(theme: &Theme) -> Self {
        let stage = SvgColor::from_rgba(theme.stage().into());
        let bg = SvgColor::from_rgba(theme.token_rgba("dt-background", colors::DT_BACKGROUND))
            .over(stage);
        let fg =
            SvgColor::from_rgba(theme.token_rgba("dt-foreground", colors::DT_FOREGROUND)).over(bg);
        let muted = SvgColor::from_rgba(
            theme.token_rgba("dt-muted-foreground", colors::DT_MUTED_FOREGROUND),
        )
        .over(bg);
        let surface = SvgColor::from_rgba(theme.token_rgba("dt-muted", colors::DT_MUTED)).over(bg);
        let surface_alt =
            SvgColor::from_rgba(theme.token_rgba("dt-card", colors::DT_CARD)).over(bg);
        let border = muted.mix(bg, 0.30);
        let line = muted;
        let accent =
            SvgColor::from_rgba(theme.accent_rgba("portal-text-brand", colors::DT_PRIMARY))
                .over(bg);
        let critical =
            SvgColor::from_rgba(theme.token_rgba("dt-destructive", colors::DT_DESTRUCTIVE))
                .over(bg);
        let success = SvgColor::from_rgba(theme.status_success().into()).over(bg);
        let warning = SvgColor::from_rgba(theme.status_warning().into()).over(bg);
        let merged = SvgColor::from_rgba(theme.pr_merged().into()).over(bg);
        let info = SvgColor::from_rgba(theme.status_info().into()).over(bg);
        let series = [
            accent,
            success,
            warning,
            merged,
            critical,
            info.mix(success, 0.5),
            accent.mix(bg, 0.32),
            warning.mix(critical, 0.45),
        ];
        Self {
            bg,
            fg,
            muted,
            line,
            surface,
            surface_alt,
            border,
            accent,
            critical,
            series,
            font_sans: FONT_BODY,
            font_mono: FONT_MONO,
        }
    }

    pub(crate) fn contrasting_text(&self, fill: SvgColor) -> SvgColor {
        let fl = fill.luminance();
        let bg_l = self.bg.luminance();
        let fg_l = self.fg.luminance();
        let contrast = |a: f32, b: f32| (a.max(b) + 0.05) / (a.min(b) + 0.05);
        if contrast(fl, bg_l) >= contrast(fl, fg_l) {
            self.bg
        } else {
            self.fg
        }
    }
}

/// Fill/stroke parameters for SVG geometric primitives.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paint {
    pub(crate) fill: Option<SvgColor>,
    pub(crate) stroke: Option<SvgColor>,
    pub(crate) width: f32,
    pub(crate) dash: Option<&'static str>,
}

impl Paint {
    pub(crate) const fn fill(color: SvgColor) -> Self {
        Self {
            fill: Some(color),
            stroke: None,
            width: 0.0,
            dash: None,
        }
    }

    pub(crate) const fn stroke(color: SvgColor, width: f32) -> Self {
        Self {
            fill: None,
            stroke: Some(color),
            width,
            dash: None,
        }
    }

    pub(crate) const fn fill_stroke(fill: SvgColor, stroke: SvgColor, width: f32) -> Self {
        Self {
            fill: Some(fill),
            stroke: Some(stroke),
            width,
            dash: None,
        }
    }

    pub(crate) const fn dashed(mut self, dash: &'static str) -> Self {
        self.dash = Some(dash);
        self
    }

    pub(crate) const fn with_dash(mut self, dash: Option<&'static str>) -> Self {
        self.dash = dash;
        self
    }
}

/// Typography parameters for SVG `<text>` elements.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextSpec {
    pub(crate) size: f32,
    pub(crate) color: SvgColor,
    pub(crate) font: &'static str,
    pub(crate) weight: u16,
    pub(crate) anchor: &'static str,
}

impl TextSpec {
    pub(crate) const fn sans(
        size: f32,
        color: SvgColor,
        weight: u16,
        anchor: &'static str,
    ) -> Self {
        Self {
            size,
            color,
            font: FONT_BODY,
            weight,
            anchor,
        }
    }

    pub(crate) const fn mono(
        size: f32,
        color: SvgColor,
        weight: u16,
        anchor: &'static str,
    ) -> Self {
        Self {
            size,
            color,
            font: FONT_MONO,
            weight,
            anchor,
        }
    }
}

/// Bounded XML string builder that stops writing once `limit` bytes would be exceeded.
pub(crate) struct XmlBuf {
    out: String,
    limit: usize,
    overflow: bool,
}

impl XmlBuf {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            out: String::with_capacity(limit.min(8192)),
            limit,
            overflow: false,
        }
    }

    fn push_str(&mut self, s: &str) {
        if self.overflow {
            return;
        }
        if self.out.len().saturating_add(s.len()) > self.limit {
            self.overflow = true;
            return;
        }
        self.out.push_str(s);
    }

    fn push_char(&mut self, c: char) {
        if self.overflow {
            return;
        }
        if self.out.len().saturating_add(c.len_utf8()) > self.limit {
            self.overflow = true;
            return;
        }
        self.out.push(c);
    }

    pub(crate) fn open_root(&mut self, width: f32, height: f32, bg: SvgColor) {
        let w = width.ceil().max(1.0);
        let h = height.ceil().max(1.0);
        self.open("svg");
        self.attr("xmlns", "http://www.w3.org/2000/svg");
        self.attr_f("width", w);
        self.attr_f("height", h);
        self.attr("viewBox", &format!("0 0 {w:.1} {h:.1}"));
        self.gt();
        self.rect(LayoutRect::new(0.0, 0.0, w, h), 0.0, Paint::fill(bg));
    }

    pub(crate) fn close_root(&mut self) {
        self.close_tag("svg");
    }

    pub(crate) fn open(&mut self, tag: &str) {
        self.push_char('<');
        self.push_str(tag);
    }

    pub(crate) fn gt(&mut self) {
        self.push_char('>');
    }

    pub(crate) fn self_close(&mut self) {
        self.push_str("/>");
    }

    pub(crate) fn close_tag(&mut self, tag: &str) {
        self.push_str("</");
        self.push_str(tag);
        self.push_char('>');
    }

    pub(crate) fn attr(&mut self, name: &str, value: &str) {
        self.push_char(' ');
        self.push_str(name);
        self.push_str("=\"");
        self.push_escaped(value);
        self.push_char('"');
    }

    pub(crate) fn attr_f(&mut self, name: &str, value: f32) {
        let mut tmp = String::new();
        let _ = write!(tmp, "{value:.2}");
        let trimmed = tmp.trim_end_matches('0').trim_end_matches('.');
        self.attr(name, if trimmed.is_empty() { "0" } else { trimmed });
    }

    pub(crate) fn push_escaped(&mut self, s: &str) {
        for ch in s.chars() {
            match ch {
                '&' => self.push_str("&amp;"),
                '<' => self.push_str("&lt;"),
                '>' => self.push_str("&gt;"),
                '"' => self.push_str("&quot;"),
                '\'' => self.push_str("&apos;"),
                c if c.is_control() && c != '\n' && c != '\t' => {}
                c => self.push_char(c),
            }
        }
    }

    fn apply_paint(&mut self, paint: Paint) {
        match paint.fill {
            Some(c) => {
                self.attr("fill", &c.rgb_css());
                if c.a < 0.999 {
                    self.attr_f("fill-opacity", c.a);
                }
            }
            None => self.attr("fill", "none"),
        }
        match paint.stroke {
            Some(c) if paint.width > 0.0 => {
                self.attr("stroke", &c.rgb_css());
                self.attr_f("stroke-width", paint.width);
                if c.a < 0.999 {
                    self.attr_f("stroke-opacity", c.a);
                }
                if let Some(d) = paint.dash {
                    self.attr("stroke-dasharray", d);
                }
            }
            _ => self.attr("stroke", "none"),
        }
    }

    pub(crate) fn rect(&mut self, r: LayoutRect, rx: f32, paint: Paint) {
        self.open("rect");
        self.attr_f("x", r.x);
        self.attr_f("y", r.y);
        self.attr_f("width", r.w.max(0.0));
        self.attr_f("height", r.h.max(0.0));
        if rx > 0.0 {
            self.attr_f("rx", rx);
            self.attr_f("ry", rx);
        }
        self.apply_paint(paint);
        self.self_close();
    }

    pub(crate) fn circle(&mut self, cx: f32, cy: f32, r: f32, paint: Paint) {
        self.open("circle");
        self.attr_f("cx", cx);
        self.attr_f("cy", cy);
        self.attr_f("r", r.max(0.0));
        self.apply_paint(paint);
        self.self_close();
    }

    pub(crate) fn line(&mut self, a: (f32, f32), b: (f32, f32), paint: Paint) {
        self.open("line");
        self.attr_f("x1", a.0);
        self.attr_f("y1", a.1);
        self.attr_f("x2", b.0);
        self.attr_f("y2", b.1);
        self.apply_paint(paint);
        self.self_close();
    }

    pub(crate) fn path(&mut self, d: &str, paint: Paint) {
        self.open("path");
        self.attr("d", d);
        self.apply_paint(paint);
        if paint.stroke.is_some() {
            self.attr("stroke-linecap", "round");
            self.attr("stroke-linejoin", "round");
        }
        self.self_close();
    }

    pub(crate) fn polygon(&mut self, pts: &[(f32, f32)], paint: Paint) {
        let mut s = String::new();
        for (i, (x, y)) in pts.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            let _ = write!(s, "{x:.2},{y:.2}");
        }
        self.open("polygon");
        self.attr("points", &s);
        self.apply_paint(paint);
        if paint.stroke.is_some() {
            self.attr("stroke-linejoin", "round");
        }
        self.self_close();
    }

    pub(crate) fn text(&mut self, x: f32, y: f32, content: &str, spec: TextSpec) {
        self.open("text");
        self.attr_f("x", x);
        self.attr_f("y", y);
        self.attr("font-family", spec.font);
        self.attr_f("font-size", spec.size);
        if spec.weight != 400 {
            self.attr("font-weight", &spec.weight.to_string());
        }
        self.attr("text-anchor", spec.anchor);
        self.attr("dominant-baseline", "central");
        self.apply_paint(Paint::fill(spec.color));
        self.gt();
        self.push_escaped(content);
        self.close_tag("text");
    }

    pub(crate) fn title_element(&mut self, text: &str) {
        self.open("title");
        self.gt();
        self.push_escaped(text);
        self.close_tag("title");
    }

    pub(crate) fn finish(self) -> Result<String, DiagramError> {
        if self.overflow {
            Err(DiagramError::SvgTooLarge)
        } else {
            Ok(self.out)
        }
    }
}

pub(crate) fn draw_title(xml: &mut XmlBuf, width: f32, title: Option<&str>, pal: &DiagramPalette) {
    let Some(t) = title.filter(|s| !s.trim().is_empty()) else {
        return;
    };
    xml.title_element(t);
    xml.text(
        width * 0.5,
        24.0,
        t,
        TextSpec::sans(15.0, pal.fg, 600, "middle"),
    );
}

pub(crate) fn draw_multiline(
    xml: &mut XmlBuf,
    center: (f32, f32),
    label: &str,
    line_h: f32,
    spec: TextSpec,
) {
    let lines = split_label_lines(label);
    let total_h = (lines.len() as f32 - 1.0) * line_h;
    let start_y = center.1 - total_h * 0.5;
    for (i, line) in lines.iter().enumerate() {
        xml.text(center.0, start_y + i as f32 * line_h, line, spec);
    }
}

/// Draws an explicit geometric endpoint marker pointing along `dir` with tip at `tip`.
pub(crate) fn draw_marker(
    xml: &mut XmlBuf,
    marker: EdgeMarker,
    tip: (f32, f32),
    dir: (f32, f32),
    pal: &DiagramPalette,
) {
    if marker == EdgeMarker::None {
        return;
    }
    let len = dir.0.hypot(dir.1).max(0.001);
    let (ux, uy) = (dir.0 / len, dir.1 / len);
    let (nx, ny) = (-uy, ux);
    let pt = |back: f32, side: f32| (tip.0 - ux * back + nx * side, tip.1 - uy * back + ny * side);
    let stroke = Paint::stroke(pal.line, 1.5);
    match marker {
        EdgeMarker::None => {}
        EdgeMarker::Arrow => {
            xml.polygon(&[tip, pt(9.5, 4.5), pt(9.5, -4.5)], Paint::fill(pal.line));
        }
        EdgeMarker::OpenArrow => {
            xml.line(pt(9.0, 4.5), tip, stroke);
            xml.line(pt(9.0, -4.5), tip, stroke);
        }
        EdgeMarker::Circle => {
            let c = pt(4.5, 0.0);
            xml.circle(c.0, c.1, 4.2, Paint::fill(pal.line));
        }
        EdgeMarker::Cross => {
            let thick = Paint::stroke(pal.line, 1.8);
            xml.line(pt(2.0, 4.0), pt(10.0, -4.0), thick);
            xml.line(pt(2.0, -4.0), pt(10.0, 4.0), thick);
        }
        EdgeMarker::HollowTriangle => {
            xml.polygon(
                &[tip, pt(11.0, 5.5), pt(11.0, -5.5)],
                Paint::fill_stroke(pal.bg, pal.line, 1.5),
            );
        }
        EdgeMarker::FilledDiamond => {
            xml.polygon(
                &[tip, pt(6.5, 4.2), pt(13.0, 0.0), pt(6.5, -4.2)],
                Paint::fill(pal.line),
            );
        }
        EdgeMarker::HollowDiamond => {
            xml.polygon(
                &[tip, pt(6.5, 4.2), pt(13.0, 0.0), pt(6.5, -4.2)],
                Paint::fill_stroke(pal.bg, pal.line, 1.5),
            );
        }
        EdgeMarker::ErOnlyOne => {
            xml.line(pt(5.0, 5.5), pt(5.0, -5.5), stroke);
            xml.line(pt(9.5, 5.5), pt(9.5, -5.5), stroke);
        }
        EdgeMarker::ErZeroOrOne => {
            xml.line(pt(5.0, 5.5), pt(5.0, -5.5), stroke);
            let c = pt(11.5, 0.0);
            xml.circle(c.0, c.1, 3.6, Paint::fill_stroke(pal.bg, pal.line, 1.5));
        }
        EdgeMarker::ErOneOrMore => {
            let root = pt(10.0, 0.0);
            xml.line(root, pt(0.0, 5.5), stroke);
            xml.line(root, pt(0.0, -5.5), stroke);
            xml.line(pt(10.5, 5.5), pt(10.5, -5.5), stroke);
        }
        EdgeMarker::ErZeroOrMore => {
            let root = pt(10.0, 0.0);
            xml.line(root, pt(0.0, 5.5), stroke);
            xml.line(root, pt(0.0, -5.5), stroke);
            let c = pt(14.0, 0.0);
            xml.circle(c.0, c.1, 3.6, Paint::fill_stroke(pal.bg, pal.line, 1.5));
        }
    }
}
