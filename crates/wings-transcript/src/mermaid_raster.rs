//! Sandboxed SVG validation, bundled-font loading, and `usvg`/`resvg`/`tiny-skia` rasterization.
//!
//! Never loads external files, URLs, system entities, scripts, or fonts outside the
//! bundled font set embedded from `crates/wings-icons/assets/fonts/`.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use gpui::{
    AssetSource, Image, ImageFormat, RenderImage, Result as GpuiResult, SharedString, SvgRenderer,
};
use tiny_skia::{Pixmap, Transform};
use usvg::{ImageHrefResolver, Node, Options, Size, Tree, fontdb};
use wings_ui::theme::{FONT_BODY, FONT_MONO};

use super::budget::{check_drawing, check_expansion};
use super::model::{Deadline, DiagramError, MAX_SVG_DEPTH, MAX_SVG_ELEMENTS, RenderLimits};
use super::xml::DiagramPalette;

const FONT_WINGS_REGULAR: &[u8] =
    include_bytes!("../../wings-icons/assets/fonts/WingsSans-Regular.ttf");
const FONT_WINGS_SEMIBOLD: &[u8] =
    include_bytes!("../../wings-icons/assets/fonts/WingsSans-SemiBold.ttf");
const FONT_WINGS_BOLD: &[u8] = include_bytes!("../../wings-icons/assets/fonts/WingsSans-Bold.ttf");
const FONT_MONO_REGULAR: &[u8] =
    include_bytes!("../../wings-icons/assets/fonts/JetBrainsMono-Regular.ttf");

/// Forbidden elements in raw untrusted fenced SVG input (lowercase).
const FORBIDDEN_ELEMENTS: &[&str] = &[
    "script",
    "foreignobject",
    "iframe",
    "object",
    "embed",
    "applet",
    "audio",
    "video",
    "image",
    "animate",
    "animatetransform",
    "animatemotion",
    "set",
    "handler",
    "listener",
    "feimage",
    "font-face-uri",
    "a",
];

/// Maximum attributes on one element; the XML parser compares each with all others.
const MAX_ATTRIBUTES: usize = 128;
/// Maximum post-parse usvg node count rasterized from a single SVG.
const MAX_USVG_NODES: usize = 4096;

/// Output of rasterizing an SVG into PNG bytes and metadata.
#[derive(Clone, Debug)]
pub struct RenderedPng {
    pub png_bytes: Arc<[u8]>,
    pub logical_width: f32,
    pub logical_height: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
}

/// Returns the process-wide font database populated solely from bundled font bytes.
pub(crate) fn bundled_fontdb() -> Arc<fontdb::Database> {
    static DB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    Arc::clone(DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        for bytes in [
            FONT_WINGS_REGULAR,
            FONT_WINGS_SEMIBOLD,
            FONT_WINGS_BOLD,
            FONT_MONO_REGULAR,
        ] {
            db.load_font_data(bytes.to_vec());
        }
        db.set_sans_serif_family(FONT_BODY);
        db.set_serif_family(FONT_BODY);
        db.set_monospace_family(FONT_MONO);
        db.set_cursive_family(FONT_BODY);
        db.set_fantasy_family(FONT_BODY);
        Arc::new(db)
    }))
}

/// Returns the number of font faces in the bundled database (strictly the 4 embedded TTFs).
#[cfg(test)]
pub(crate) fn bundled_font_face_count() -> usize {
    bundled_fontdb().len()
}

pub(crate) fn locked_options(current_color: Option<String>) -> Options<'static> {
    let default_size = Size::from_wh(300.0, 150.0);
    let mut opt = Options {
        resources_dir: None,
        dpi: 96.0,
        font_family: FONT_BODY.to_owned(),
        font_size: 13.0,
        fontdb: bundled_fontdb(),
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        style_sheet: current_color,
        ..Options::default()
    };
    if let Some(sz) = default_size {
        opt.default_size = sz;
    }
    opt
}

/// Validates a raw untrusted SVG fence against external loads, DTDs, entities, scripts,
/// event handlers, `@import`/`@font-face`, excessive elements, and deep nesting.
pub(crate) fn validate_untrusted_svg(
    raw: &str,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<String, DiagramError> {
    if raw.len() > limits.max_source_bytes || raw.len() > limits.max_svg_bytes {
        return Err(DiagramError::SourceTooLarge);
    }
    let s = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
    if s.is_empty() {
        return Err(DiagramError::Empty);
    }
    if s.contains('\0') {
        return Err(DiagramError::UnsafeSvg);
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut elements = 0usize;
    let mut saw_root = false;
    let mut in_style = false;
    let mut style_start = 0usize;

    while i < bytes.len() {
        deadline.check()?;
        if bytes[i] == b'&' {
            i = check_entity_ref(s, i)?;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if s[i..].starts_with("<!--") {
            let end = s[i + 4..].find("-->").ok_or(DiagramError::UnsafeSvg)?;
            i += 4 + end + 3;
            continue;
        }
        if s[i..].starts_with("<![CDATA[") {
            let end = s[i + 9..].find("]]>").ok_or(DiagramError::UnsafeSvg)?;
            if in_style {
                validate_style_css(&s[i + 9..i + 9 + end])?;
            }
            i += 9 + end + 3;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'!') {
            // Reject `<!DOCTYPE`, `<!ENTITY`, `<!ELEMENT`, `<!ATTLIST`, `<!NOTATION`, etc.
            return Err(DiagramError::UnsafeSvg);
        }
        if bytes.get(i + 1) == Some(&b'?') {
            let end = s[i + 2..].find("?>").ok_or(DiagramError::UnsafeSvg)?;
            let pi = s[i + 2..i + 2 + end].trim();
            // Permit only plain `<?xml version="..."?>` (never `<?xml-stylesheet ...?>`).
            let is_xml = pi.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("xml"))
                && pi.as_bytes().get(3).is_some_and(u8::is_ascii_whitespace);
            if !is_xml {
                return Err(DiagramError::UnsafeSvg);
            }
            i += 2 + end + 2;
            continue;
        }
        let close_gt = find_tag_end(s, i + 1).ok_or(DiagramError::UnsafeSvg)?;
        let tag_body = s[i + 1..close_gt].trim();
        if tag_body.is_empty() {
            return Err(DiagramError::UnsafeSvg);
        }
        if let Some(closing) = tag_body.strip_prefix('/') {
            let name = closing.trim().to_ascii_lowercase();
            let local = name.rsplit_once(':').map_or(name.as_str(), |(_, r)| r);
            if in_style && local == "style" {
                validate_style_css(&s[style_start..i])?;
                in_style = false;
            }
            depth = depth.saturating_sub(1);
            i = close_gt + 1;
            continue;
        }
        let self_closing = tag_body.ends_with('/');
        let inner = tag_body.strip_suffix('/').unwrap_or(tag_body).trim_end();
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let name = inner[..name_end].to_ascii_lowercase();
        let local = name.rsplit_once(':').map_or(name.as_str(), |(_, r)| r);
        if !saw_root {
            if local != "svg" {
                return Err(DiagramError::InvalidSyntax);
            }
            saw_root = true;
        }
        if FORBIDDEN_ELEMENTS.contains(&local) {
            return Err(DiagramError::UnsafeSvg);
        }
        elements += 1;
        if elements > MAX_SVG_ELEMENTS {
            return Err(DiagramError::SvgTooLarge);
        }
        if !self_closing {
            depth += 1;
            if depth > MAX_SVG_DEPTH {
                return Err(DiagramError::NestingTooDeep);
            }
            if local == "style" {
                in_style = true;
                style_start = close_gt + 1;
            }
        }
        validate_attributes(&inner[name_end..], deadline)?;
        i = close_gt + 1;
    }
    if !saw_root || in_style || depth != 0 {
        return Err(DiagramError::InvalidSyntax);
    }
    Ok(s.to_owned())
}

fn check_entity_ref(s: &str, start: usize) -> Result<usize, DiagramError> {
    let tail = &s[start + 1..];
    let semi = tail.find(';').ok_or(DiagramError::UnsafeSvg)?;
    if semi == 0 || semi > 16 {
        return Err(DiagramError::UnsafeSvg);
    }
    let name = &tail[..semi];
    if matches!(name, "amp" | "lt" | "gt" | "quot" | "apos") {
        return Ok(start + 1 + semi + 1);
    }
    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"))
        && !hex.is_empty()
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(start + 1 + semi + 1);
    }
    if let Some(dec) = name.strip_prefix('#')
        && !dec.is_empty()
        && dec.bytes().all(|b| b.is_ascii_digit())
    {
        return Ok(start + 1 + semi + 1);
    }
    Err(DiagramError::UnsafeSvg)
}

fn find_tag_end(s: &str, mut i: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        } else if b == b'<' {
            return None;
        }
        i += 1;
    }
    None
}

fn validate_attributes(raw: &str, deadline: &mut Deadline) -> Result<(), DiagramError> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut count = 0usize;
    while i < bytes.len() {
        deadline.check()?;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        count += 1;
        if count > MAX_ATTRIBUTES {
            return Err(DiagramError::SvgTooLarge);
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = raw[name_start..i].to_ascii_lowercase();
        let local = name.rsplit_once(':').map_or(name.as_str(), |(_, r)| r);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if let Some(&q) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') {
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(DiagramError::UnsafeSvg);
                }
                let v = &raw[vs..i];
                i += 1;
                v
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &raw[vs..i]
            }
        } else {
            ""
        };
        if local.starts_with("on") || local == "src" || local == "action" || local == "formaction" {
            return Err(DiagramError::UnsafeSvg);
        }
        if local == "href" {
            let trimmed = value.trim();
            if !trimmed.starts_with('#') || trimmed.len() <= 1 {
                return Err(DiagramError::UnsafeSvg);
            }
            if !trimmed[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(DiagramError::UnsafeSvg);
            }
        }
        if local == "style" {
            validate_style_css(value)?;
        } else if value.to_ascii_lowercase().contains("url(") {
            validate_css_urls(value)?;
        }
        let lower_val = value.to_ascii_lowercase();
        if lower_val.contains("javascript:")
            || lower_val.contains("vbscript:")
            || lower_val.contains("file:")
            || lower_val.contains("data:")
            || lower_val.contains("http:")
            || lower_val.contains("https:")
        {
            if name == "xmlns" || name.starts_with("xmlns:") {
                if !matches!(
                    value.trim(),
                    "http://www.w3.org/2000/svg"
                        | "http://www.w3.org/1999/xlink"
                        | "http://www.w3.org/XML/1998/namespace"
                ) {
                    return Err(DiagramError::UnsafeSvg);
                }
            } else {
                return Err(DiagramError::UnsafeSvg);
            }
        }
        // Check entity references inside attribute values too.
        let mut ei = 0;
        while let Some(rel) = value[ei..].find('&') {
            ei = check_entity_ref(value, ei + rel)?;
        }
    }
    Ok(())
}

fn validate_style_css(css: &str) -> Result<(), DiagramError> {
    let lower = css.to_ascii_lowercase();
    if lower.contains("@import")
        || lower.contains("@font-face")
        || lower.contains("expression(")
        || lower.contains("javascript:")
        || lower.contains("file:")
        || lower.contains("http:")
        || lower.contains("https:")
        || lower.contains("data:")
    {
        return Err(DiagramError::UnsafeSvg);
    }
    validate_css_urls(css)
}

fn validate_css_urls(text: &str) -> Result<(), DiagramError> {
    let lower = text.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("url(") {
        let start = pos + rel + 4;
        let end_rel = lower[start..].find(')').ok_or(DiagramError::UnsafeSvg)?;
        let inner = text[start..start + end_rel]
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim();
        if !inner.starts_with('#')
            || inner.len() <= 1
            || !inner[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(DiagramError::UnsafeSvg);
        }
        pos = start + end_rel + 1;
    }
    Ok(())
}

fn count_usvg_nodes(node: &Node, total: &mut usize) -> Result<(), DiagramError> {
    *total += 1;
    if *total > MAX_USVG_NODES {
        return Err(DiagramError::SvgTooLarge);
    }
    if let Node::Group(group) = node {
        for child in group.children() {
            count_usvg_nodes(child, total)?;
        }
    }
    Ok(())
}

/// Parses and rasterizes an SVG document into bounded PNG bytes using `usvg`/`resvg`/`tiny-skia`.
///
/// Set `untrusted = true` for raw user-supplied fenced `svg` blocks (applies strict validation
/// and intrinsic dimension rejection). Generated Mermaid SVGs pass `untrusted = false`.
pub(crate) fn rasterize_svg(
    svg: &str,
    untrusted: bool,
    scale: f32,
    pal: &DiagramPalette,
    limits: &RenderLimits,
    deadline: &mut Deadline,
) -> Result<RenderedPng, DiagramError> {
    deadline.check_now()?;
    if svg.len() > limits.max_svg_bytes {
        return Err(DiagramError::SvgTooLarge);
    }
    let clean = if untrusted {
        let clean = validate_untrusted_svg(svg, limits, deadline)?;
        check_expansion(&clean)?;
        deadline.check_now()?;
        Some(clean)
    } else {
        None
    };
    let doc = clean.as_deref().unwrap_or(svg);
    let style_sheet = untrusted.then(|| format!("* {{ color: {}; }}", pal.fg.rgb_css()));
    let opt = locked_options(style_sheet);
    let tree = Tree::from_str(doc, &opt).map_err(|_| {
        if untrusted {
            DiagramError::UnsafeSvg
        } else {
            DiagramError::RasterFailed
        }
    })?;
    deadline.check_now()?;

    let mut total_nodes = 0usize;
    for child in tree.root().children() {
        count_usvg_nodes(child, &mut total_nodes)?;
    }

    let sz = tree.size();
    let (lw, lh) = (sz.width(), sz.height());
    if !lw.is_finite() || !lh.is_finite() || lw <= 0.0 || lh <= 0.0 {
        return Err(DiagramError::DimensionsTooLarge);
    }
    if untrusted && (lw > limits.max_svg_intrinsic_dim || lh > limits.max_svg_intrinsic_dim) {
        return Err(DiagramError::DimensionsTooLarge);
    }

    if limits.max_raster_dim == 0 || limits.max_raster_pixels == 0 {
        return Err(DiagramError::DimensionsTooLarge);
    }
    let requested_scale = scale.clamp(1.0, 3.0);
    let max_dim = limits.max_raster_dim as f32;
    let dim_fit = (max_dim / lw).min(max_dim / lh);
    let mut eff_scale = requested_scale.min(dim_fit);
    if !eff_scale.is_finite() || eff_scale <= 0.0 {
        return Err(DiagramError::DimensionsTooLarge);
    }
    let target_px = (lw * eff_scale) as f64 * (lh * eff_scale) as f64;
    let too_many = target_px > limits.max_raster_pixels as f64;
    if too_many {
        eff_scale *= ((limits.max_raster_pixels as f64) / target_px).sqrt() as f32;
    }
    let sized = |scale: f32| {
        let round_dim = |v: f32| if too_many { v.floor() } else { v.ceil() };
        let pw = (round_dim(lw * scale) as u32).clamp(1, limits.max_raster_dim);
        let ph = (round_dim(lh * scale) as u32).clamp(1, limits.max_raster_dim);
        let fit = (pw as f32 / lw).min(ph as f32 / lh);
        (pw, ph, fit)
    };
    // Rendering cannot be interrupted, so its work is bounded first. A diagram that is too
    // much at full sharpness is drawn at half.
    let (mut pw, mut ph, mut fit) = sized(eff_scale);
    if check_drawing(&tree, fit, (pw, ph)).is_err() {
        (pw, ph, fit) = sized(eff_scale * 0.5);
        check_drawing(&tree, fit, (pw, ph))?;
    }
    if u64::from(pw) * u64::from(ph) > limits.max_raster_pixels {
        return Err(DiagramError::DimensionsTooLarge);
    }
    deadline.check_now()?;

    let mut pixmap = Pixmap::new(pw, ph).ok_or(DiagramError::DimensionsTooLarge)?;
    // Fill with theme bg so both raw fenced SVGs and clamped-dimension ceil seams stay opaque.
    let c = pal.bg;
    pixmap.fill(tiny_skia::Color::from_rgba8(c.r, c.g, c.b, 255));
    resvg::render(&tree, Transform::from_scale(fit, fit), &mut pixmap.as_mut());

    let png = pixmap
        .encode_png()
        .map_err(|_| DiagramError::RasterFailed)?;
    Ok(RenderedPng {
        png_bytes: Arc::from(png),
        logical_width: lw,
        logical_height: lh,
        pixel_width: pw,
        pixel_height: ph,
    })
}

struct EmptyAssets;

impl AssetSource for EmptyAssets {
    fn load(&self, _: &str) -> GpuiResult<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _: &str) -> GpuiResult<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Decodes rasterized PNG bytes into a single-frame GPUI [`RenderImage`] (safe off UI thread).
pub(crate) fn decode_png_to_render_image(png: &[u8]) -> Option<Arc<RenderImage>> {
    let image = Image::from_bytes(ImageFormat::Png, png.to_vec());
    let rendered = image
        .to_image_data(SvgRenderer::new(Arc::new(EmptyAssets)))
        .ok()?;
    (rendered.frame_count() == 1).then_some(rendered)
}
