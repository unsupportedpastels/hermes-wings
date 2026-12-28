//! Work limits for SVG documents, checked before the work starts.
//!
//! `usvg` and `resvg` cannot be interrupted, so a document is measured twice: once as XML, to
//! bound what references and style rules expand to, and once as a parsed tree, to bound the
//! pixels drawn and the memory held while drawing.

use std::collections::HashMap;

use tiny_skia::PathSegment;
use usvg::roxmltree::{Document, Node as XmlNode};
use usvg::{Group, Node, Paint, Path, Transform, Tree, filter};

use super::model::DiagramError;

/// Elements after every reference is expanded.
const MAX_EXPANDED: usize = 16_384;
/// Nesting after every reference is expanded.
const MAX_EXPANDED_DEPTH: usize = 128;
/// Attribute and text bytes read across all expanded elements.
const MAX_EXPANDED_BYTES: usize = 4 * 1024 * 1024;
const MAX_TEXT_CHARS: usize = 20_000;
/// Style rules times elements they are tried on.
const MAX_STYLE_MATCHES: usize = 400_000;
/// References one element or style sheet may name.
const MAX_REFS: usize = 64;
/// Parts of one selector; longer ones can take exponential time to match.
const MAX_SELECTOR_PARTS: usize = 3;

/// Drawing work, in units of about one simple pixel: about a second at worst.
const MAX_WORK: f64 = 300.0e6;
/// Pixels of temporary layers alive at one time (4 bytes each).
const MAX_LIVE_PIXELS: f64 = 32.0e6;
const MAX_VISITS: usize = 20_000;
const MAX_DASHES: f64 = 100_000.0;

struct Expansion<'a, 'i> {
    ids: HashMap<&'a str, XmlNode<'a, 'i>>,
    style_refs: Vec<(String, String)>,
    elements: usize,
    bytes: usize,
    chars: usize,
    stack: Vec<usize>,
}

/// Rejects a document whose references or style rules would expand to too much work.
pub(crate) fn check_expansion(svg: &str) -> Result<(), DiagramError> {
    let doc = Document::parse(svg).map_err(|_| DiagramError::UnsafeSvg)?;
    let css: String = doc
        .descendants()
        .filter(|n| n.tag_name().name().eq_ignore_ascii_case("style"))
        .flat_map(|n| n.children())
        .filter_map(|n| n.text())
        .collect();
    let css = without_comments(&css);
    check_selectors(&css, doc.descendants().filter(XmlNode::is_element).count())?;
    let mut ids = HashMap::new();
    for node in doc.descendants() {
        if let Some(id) = node.attribute("id")
            && ids.insert(id, node).is_some()
        {
            // Which of the two a reference means is up to the parser.
            return Err(DiagramError::UnsafeSvg);
        }
    }
    let mut style_refs = declared_refs(&css)?;
    style_refs.retain(|r| ids.contains_key(r.1.as_str()));
    let mut walk = Expansion {
        style_refs,
        ids,
        elements: 0,
        bytes: 0,
        chars: 0,
        stack: Vec::new(),
    };
    walk.visit(doc.root_element(), &[])
}

fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some((before, after)) = rest.split_once("/*") {
        out.push_str(before);
        out.push(' ');
        rest = after.split_once("*/").map_or("", |(_, tail)| tail);
    }
    out.push_str(rest);
    out
}

fn check_selectors(css: &str, elements: usize) -> Result<(), DiagramError> {
    let mut rules = 0usize;
    for block in css.split('}') {
        let Some((selectors, _)) = block.split_once('{') else {
            continue;
        };
        for selector in selectors.split(',') {
            rules += 1;
            let parts = selector
                .split(|c: char| c.is_whitespace() || matches!(c, '>' | '+' | '~'))
                .filter(|p| !p.is_empty())
                .count();
            if parts > MAX_SELECTOR_PARTS {
                return Err(DiagramError::SvgTooLarge);
            }
        }
    }
    if rules.saturating_mul(elements) > MAX_STYLE_MATCHES {
        return Err(DiagramError::SvgTooLarge);
    }
    Ok(())
}

/// `(property, id)` for every `property: ... url(#id)` in CSS declarations.
fn declared_refs(css: &str) -> Result<Vec<(String, String)>, DiagramError> {
    let mut out = Vec::new();
    for declaration in css.split([';', '{', '}']) {
        if let Some((name, value)) = declaration.split_once(':') {
            url_refs(name, value, &mut out)?;
        }
    }
    Ok(out)
}

fn url_refs(name: &str, value: &str, out: &mut Vec<(String, String)>) -> Result<(), DiagramError> {
    let lower = value.to_ascii_lowercase();
    let mut at = 0;
    while let Some(found) = lower[at..].find("url(") {
        let start = at + found + 4;
        let end = lower[start..].find(')').map_or(value.len(), |e| start + e);
        let id = value[start..end]
            .trim()
            .trim_matches(['"', '\''])
            .trim()
            .trim_start_matches('#');
        let pair = (name.trim().to_ascii_lowercase(), id.to_owned());
        if !out.contains(&pair) {
            out.push(pair);
        }
        if out.len() > MAX_REFS {
            return Err(DiagramError::SvgTooLarge);
        }
        at = end;
    }
    Ok(())
}

fn is_inherited(property: &str) -> bool {
    property.starts_with("marker") || matches!(property, "fill" | "stroke")
}

impl Expansion<'_, '_> {
    fn visit(
        &mut self,
        node: XmlNode<'_, '_>,
        inherited: &[(String, String)],
    ) -> Result<(), DiagramError> {
        self.elements += 1;
        if self.elements > MAX_EXPANDED {
            return Err(DiagramError::SvgTooLarge);
        }
        if self.stack.len() >= MAX_EXPANDED_DEPTH {
            return Err(DiagramError::NestingTooDeep);
        }
        self.stack.push(node.id().get_usize());
        let mut own: Vec<(String, String)> = Vec::new();
        let mut points = 1usize;
        for attr in node.attributes() {
            self.bytes += attr.value().len() + 8;
            match attr.name() {
                "href" => own.push((
                    "href".to_owned(),
                    attr.value().trim().trim_start_matches('#').to_owned(),
                )),
                "style" => own.extend(declared_refs(attr.value())?),
                "d" | "points" => {
                    points += attr
                        .value()
                        .split(|c: char| !c.is_ascii_digit() && c != '.')
                        .filter(|p| !p.is_empty())
                        .count();
                }
                name => url_refs(name, attr.value(), &mut own)?,
            }
        }
        for text in node.children().filter_map(|c| c.text()) {
            self.bytes += text.len();
            self.chars += text.chars().count();
        }
        if self.bytes > MAX_EXPANDED_BYTES || self.chars > MAX_TEXT_CHARS {
            return Err(DiagramError::SvgTooLarge);
        }

        let mut passed: Vec<(String, String)> = inherited.to_vec();
        passed.extend(own.iter().filter(|r| is_inherited(&r.0)).cloned());
        if passed.len() > MAX_REFS {
            return Err(DiagramError::SvgTooLarge);
        }
        let is_shape = matches!(
            node.tag_name().name(),
            "path"
                | "rect"
                | "circle"
                | "ellipse"
                | "line"
                | "polyline"
                | "polygon"
                | "text"
                | "tspan"
                | "textPath"
        );
        let mut used: Vec<(String, String)> =
            own.into_iter().filter(|r| !is_inherited(&r.0)).collect();
        if is_shape {
            used.extend(passed.iter().cloned());
        }
        for (property, id) in used {
            self.follow(&property, &id, points, true)?;
        }
        for (property, id) in self.style_refs.clone() {
            if is_shape || !is_inherited(&property) {
                self.follow(&property, &id, points, false)?;
            }
        }
        for child in node.children().filter(XmlNode::is_element) {
            self.visit(child, &passed)?;
        }
        self.stack.pop();
        Ok(())
    }

    /// Counts what one reference expands to; a marker repeats at every point of a line.
    fn follow(
        &mut self,
        property: &str,
        id: &str,
        points: usize,
        explicit: bool,
    ) -> Result<(), DiagramError> {
        let Some(&target) = self.ids.get(id) else {
            return Ok(());
        };
        if self.stack.contains(&target.id().get_usize()) {
            // A general `marker-end` rule also matches the shapes inside the marker.
            return if explicit || !property.starts_with("marker") {
                Err(DiagramError::UnsafeSvg)
            } else {
                Ok(())
            };
        }
        let before = (self.elements, self.bytes, self.chars);
        self.visit(target, &[])?;
        if matches!(property, "marker" | "marker-mid") {
            let again = points.saturating_sub(1);
            let more =
                |now: usize, was: usize| now.saturating_add((now - was).saturating_mul(again));
            self.elements = more(self.elements, before.0);
            self.bytes = more(self.bytes, before.1);
            self.chars = more(self.chars, before.2);
            if self.elements > MAX_EXPANDED {
                return Err(DiagramError::SvgTooLarge);
            }
        }
        Ok(())
    }
}

/// What the renderer is drawing into.
#[derive(Clone, Copy)]
struct Target {
    ts: Transform,
    pixels: f64,
    /// Longest useful run of one line inside the target.
    side: f64,
    /// Pixels of layers held while this is drawn.
    live: f64,
    in_clip: bool,
}

struct Drawing {
    canvas: f64,
    work: f64,
    dashes: f64,
    visits: usize,
}

/// Rejects a tree that would take too long or too much memory to draw at this size.
pub(crate) fn check_drawing(tree: &Tree, scale: f32, size: (u32, u32)) -> Result<(), DiagramError> {
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    let mut drawing = Drawing {
        canvas: w * h,
        work: 0.0,
        dashes: 0.0,
        visits: 0,
    };
    let target = Target {
        ts: Transform::from_scale(scale, scale),
        pixels: w * h,
        side: w + h,
        live: 0.0,
        in_clip: false,
    };
    drawing.children(tree.root(), target)
}

/// The renderer uses a much slower method for blurs below two pixels.
fn blur_weight(x: f32, y: f32, ts: Transform) -> f64 {
    let (sx, sy) = scales(ts);
    if (f64::from(x) * sx).max(f64::from(y) * sy) < 2.1 {
        180.0
    } else {
        35.0
    }
}

fn scales(ts: Transform) -> (f64, f64) {
    let (x, y) = ts.get_scale();
    (f64::from(x), f64::from(y))
}

impl Drawing {
    fn add(&mut self, work: f64) -> Result<(), DiagramError> {
        self.work += work;
        // Written so that a NaN is rejected too.
        if self.work <= MAX_WORK {
            Ok(())
        } else {
            Err(DiagramError::SvgTooLarge)
        }
    }

    fn hold(target: Target, pixels: f64) -> Result<f64, DiagramError> {
        let live = target.live + pixels;
        if live <= MAX_LIVE_PIXELS {
            Ok(live)
        } else {
            Err(DiagramError::SvgTooLarge)
        }
    }

    fn children(&mut self, group: &Group, target: Target) -> Result<(), DiagramError> {
        for node in group.children() {
            self.visits += 1;
            if self.visits > MAX_VISITS {
                return Err(DiagramError::SvgTooLarge);
            }
            match node {
                Node::Group(g) => self.group(g, target)?,
                Node::Path(p) => self.path(p, target)?,
                Node::Text(t) => self.group(t.flattened(), target)?,
                Node::Image(_) => return Err(DiagramError::UnsafeSvg),
            }
        }
        Ok(())
    }

    fn group(&mut self, group: &Group, mut target: Target) -> Result<(), DiagramError> {
        target.ts = target.ts.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.children(group, target);
        }
        let (sx, sy) = scales(target.ts);
        let bounds = group.layer_bounding_box();
        let straight =
            (f64::from(bounds.width()) * sx + 5.0) * (f64::from(bounds.height()) * sy + 5.0);
        let turned = bounds.transform(target.ts).map_or(straight, |b| {
            (f64::from(b.width()) + 5.0) * (f64::from(b.height()) + 5.0)
        });
        // The renderer cuts layers to five times the canvas in each direction; a turned one
        // can be twice that.
        let layer = if target.in_clip {
            target.pixels
        } else {
            straight.max(turned).min(self.canvas * 50.0)
        };
        target.live = Self::hold(target, layer)?;
        target.pixels = layer;
        target.side = target.side.max(layer.sqrt() * 2.0);
        self.add(layer * 4.0)?;
        self.children(group, target)?;
        for f in group.filters() {
            self.filter(f, target, sx.max(sy))?;
        }
        if let Some(clip) = group.clip_path() {
            self.clip(clip, target)?;
        }
        if let Some(mask) = group.mask() {
            self.mask(mask, target)?;
        }
        Ok(())
    }

    fn clip(&mut self, clip: &usvg::ClipPath, target: Target) -> Result<(), DiagramError> {
        let mut inner = target;
        inner.live = Self::hold(target, target.pixels * 1.25)?;
        inner.ts = target.ts.pre_concat(clip.transform());
        inner.in_clip = true;
        self.add(target.pixels * 4.0)?;
        self.children(clip.root(), inner)?;
        inner.ts = target.ts;
        clip.clip_path().map_or(Ok(()), |c| self.clip(c, inner))
    }

    fn mask(&mut self, mask: &usvg::Mask, target: Target) -> Result<(), DiagramError> {
        let mut inner = target;
        inner.live = Self::hold(target, target.pixels * 1.25)?;
        self.add(target.pixels * 5.0)?;
        self.children(mask.root(), inner)?;
        mask.mask().map_or(Ok(()), |m| self.mask(m, inner))
    }

    fn filter(
        &mut self,
        f: &filter::Filter,
        target: Target,
        scale: f64,
    ) -> Result<(), DiagramError> {
        // Every step keeps its result until the filter ends, plus working copies.
        let steps = f.primitives().len() as f64;
        Self::hold(target, target.pixels * (steps + 2.0))?;
        for step in f.primitives() {
            let weight = match step.kind() {
                filter::Kind::Image(_) => return Err(DiagramError::UnsafeSvg),
                filter::Kind::Turbulence(t) => 40.0 * f64::from(t.num_octaves().max(1)),
                filter::Kind::ConvolveMatrix(m) => {
                    let m = m.matrix();
                    4.0 + f64::from(m.columns()) * f64::from(m.rows()) * 2.0
                }
                filter::Kind::Morphology(m) => {
                    let across = |r: f32| (f64::from(r) * scale * 2.0 + 2.0).min(target.side);
                    4.0 + across(m.radius_x().get()) * across(m.radius_y().get())
                }
                filter::Kind::DiffuseLighting(_) | filter::Kind::SpecularLighting(_) => 40.0,
                filter::Kind::GaussianBlur(b) => {
                    blur_weight(b.std_dev_x().get(), b.std_dev_y().get(), target.ts)
                }
                filter::Kind::DropShadow(s) => {
                    10.0 + blur_weight(s.std_dev_x().get(), s.std_dev_y().get(), target.ts)
                }
                filter::Kind::Merge(m) => 2.0 + m.inputs().len() as f64 * 2.0,
                _ => 6.0,
            };
            self.add(target.pixels * weight)?;
        }
        Ok(())
    }

    fn path(&mut self, path: &Path, target: Target) -> Result<(), DiagramError> {
        let (sx, sy) = scales(target.ts);
        let scale = sx.max(sy);
        // Length as drawn, and the part of it that can matter inside the target.
        let (mut length, mut useful, mut parts) = (0.0f64, 0.0f64, 0.0f64);
        let (mut start, mut at) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
        for segment in path.data().segments() {
            let (points, count): ([(f32, f32); 3], usize) = match segment {
                PathSegment::MoveTo(p) => {
                    (start, at) = ((p.x, p.y), (p.x, p.y));
                    continue;
                }
                PathSegment::LineTo(p) => ([(p.x, p.y); 3], 1),
                PathSegment::QuadTo(a, p) => ([(a.x, a.y), (p.x, p.y), (p.x, p.y)], 2),
                PathSegment::CubicTo(a, b, p) => ([(a.x, a.y), (b.x, b.y), (p.x, p.y)], 3),
                PathSegment::Close => ([start; 3], 1),
            };
            let mut run = 0.0;
            for p in &points[..count] {
                run += f64::from(p.0 - at.0).hypot(f64::from(p.1 - at.1));
                at = *p;
            }
            length += run;
            useful += (run * scale).min(target.side);
            parts += if count == 1 { 100.0 } else { 600.0 };
        }
        let area = |b: usvg::Rect| {
            let (w, h) = (f64::from(b.width()) * sx, f64::from(b.height()) * sy);
            ((w + 2.0) * (h + 2.0)).min(target.pixels)
        };
        if let Some(fill) = path.fill() {
            let cost = self.paint(fill.paint(), target)?;
            self.add(area(path.bounding_box()) * cost + useful * 4.0 + parts)?;
        }
        if let Some(stroke) = path.stroke() {
            let cost = self.paint(stroke.paint(), target)?;
            let width = f64::from(stroke.width().get()) * scale + 2.0;
            let inked = (useful * width).min(area(path.stroke_bounding_box()));
            self.add(inked * cost + useful * 8.0 + parts * 4.0)?;
            if let Some(dashes) = stroke.dasharray() {
                let cycle: f64 = dashes.iter().map(|d| f64::from(*d)).sum();
                self.dashes += length / cycle.max(1e-9) * dashes.len() as f64;
                if self.dashes > MAX_DASHES {
                    return Err(DiagramError::SvgTooLarge);
                }
                self.add(length / cycle.max(1e-9) * dashes.len() as f64 * 400.0)?;
            }
        }
        Ok(())
    }

    /// Cost of one pixel of `paint`. A pattern is drawn into a layer of its own first.
    fn paint(&mut self, paint: &Paint, target: Target) -> Result<f64, DiagramError> {
        let stops = |n: usize| 4.0 + n as f64;
        Ok(match paint {
            Paint::Color(_) => 1.0,
            Paint::LinearGradient(g) => stops(g.stops().len()),
            Paint::RadialGradient(g) => stops(g.stops().len()),
            Paint::Pattern(p) => {
                let (sx, sy) = scales(target.ts.pre_concat(p.transform()));
                let (w, h) = (
                    f64::from(p.rect().width()) * sx,
                    f64::from(p.rect().height()) * sy,
                );
                let mut inner = target;
                inner.pixels = w * h;
                inner.side = w + h;
                inner.live = Self::hold(target, inner.pixels)?;
                inner.ts = Transform::from_scale(sx as f32, sy as f32);
                inner.in_clip = false;
                self.add(inner.pixels)?;
                self.children(p.root(), inner)?;
                16.0
            }
        })
    }
}
