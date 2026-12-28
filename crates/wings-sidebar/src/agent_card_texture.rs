//! CRT texture layer of an agent card (`portal-sidebar.css:1653-1670`).
//!
//! Desktop paints `sidebar-agent-crt.avif` over a copy of the card's own ground with
//! `background-blend-mode: color-dodge`, at `--portal-sidebar-agent-texture-opacity`. GPUI has no
//! blend modes, so the same dodge is computed per pixel here, cached by ground color and size, and
//! painted at that opacity over the card's background.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use wings_ui::scale::px;

use gpui::{
    Corners, Div, HitboxBehavior, Hsla, Image, ImageFormat, IntoElement, ParentElement,
    RenderImage, Rgba, Styled, canvas, div,
};
use wings_icons::AGENT_CARD_TEXTURE_WEBP;
use wings_tokens::generated::{self, radius};
use wings_ui::Theme;
use wings_ui::image_memory::ImageCache;

use crate::avatar::empty_svg_renderer;

const TEXTURE_W: usize = 612;
const TEXTURE_H: usize = 1329;
/// Baked widths round up to this many device pixels so a sidebar resize reuses images.
const WIDTH_STEP_PX: usize = 16;
const MAX_BAKED_W: usize = 2048;
const MAX_BAKED_H: usize = 512;
const MAX_CACHE_ENTRIES: usize = 48;
/// Dragging the sidebar edge bakes two grounds per card and step; the old widths go first.
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// A card ground: CSS gradient angle in degrees and its two opaque stops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardGround {
    pub(crate) angle: f32,
    pub(crate) from: Hsla,
    pub(crate) to: Hsla,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TextureKey {
    size: (usize, usize),
    angle: u32,
    from: [u8; 3],
    to: [u8; 3],
}

/// `--portal-sidebar-agent-texture-opacity` for `theme` (`0.05` dark, `0.9` light).
pub(crate) fn texture_opacity(theme: &Theme) -> f32 {
    generated::opacity("portal-sidebar-agent-texture-opacity").map_or(0.0, |p| theme.scalar(p))
}

/// CSS `color-dodge` of `source` over `backdrop`, both in `0..=1`.
pub(crate) fn color_dodge(backdrop: f32, source: f32) -> f32 {
    if backdrop <= 0.0 {
        0.0
    } else if source >= 1.0 {
        1.0
    } else {
        (backdrop / (1.0 - source)).min(1.0)
    }
}

fn rgb8(color: Hsla) -> [u8; 3] {
    let c = Rgba::from(color);
    [c.r, c.g, c.b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Decodes the bundled texture once into one gray byte per pixel.
fn texture_luma() -> Option<&'static [u8]> {
    static LUMA: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    LUMA.get_or_init(|| {
        let image = Image::from_bytes(ImageFormat::Webp, AGENT_CARD_TEXTURE_WEBP.to_vec());
        let rendered = image.to_image_data(empty_svg_renderer()).ok()?;
        let bytes = rendered.as_bytes(0)?;
        (bytes.len() == TEXTURE_W * TEXTURE_H * 4)
            .then(|| bytes.as_chunks::<4>().0.iter().map(|p| p[1]).collect())
    })
    .as_deref()
}

/// Maps output pixels to source texels for `center / cover`, returning `(scale, origin_x, origin_y)`.
fn cover_mapping(w: usize, h: usize) -> (f32, f32, f32) {
    let scale = (w as f32 / TEXTURE_W as f32).max(h as f32 / TEXTURE_H as f32);
    let step = 1.0 / scale;
    (
        step,
        (TEXTURE_W as f32 - w as f32 * step) / 2.0,
        (TEXTURE_H as f32 - h as f32 * step) / 2.0,
    )
}

fn texel_span(origin: f32, step: f32, index: usize, limit: usize) -> std::ops::Range<usize> {
    let start = ((origin + index as f32 * step).max(0.0) as usize).min(limit - 1);
    let end = ((origin + (index + 1) as f32 * step).round().max(0.0) as usize).min(limit);
    start..end.max(start + 1)
}

fn bake(luma: &[u8], key: &TextureKey) -> Option<Arc<RenderImage>> {
    let (w, h) = key.size;
    let (step, ox, oy) = cover_mapping(w, h);
    let (sin, cos) = f32::from_bits(key.angle).to_radians().sin_cos();
    let span = (w as f32 * sin).abs() + (h as f32 * cos).abs();
    let columns: Vec<_> = (0..w).map(|x| texel_span(ox, step, x, TEXTURE_W)).collect();
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.reserve(w * h * 3);
    for y in 0..h {
        let rows = texel_span(oy, step, y, TEXTURE_H);
        let dy = y as f32 + 0.5 - h as f32 / 2.0;
        for (x, cols) in columns.iter().enumerate() {
            let mut sum = 0u32;
            for row in rows.clone() {
                let line = row * TEXTURE_W;
                sum += luma[line + cols.start..line + cols.end]
                    .iter()
                    .map(|v| u32::from(*v))
                    .sum::<u32>();
            }
            let source = sum as f32 / (rows.len() * cols.len()) as f32 / 255.0;
            let dx = x as f32 + 0.5 - w as f32 / 2.0;
            let t = ((dx * sin - dy * cos) / span + 0.5).clamp(0.0, 1.0);
            for (from, to) in key.from.iter().zip(key.to) {
                let ground = (f32::from(*from) * (1.0 - t) + f32::from(to) * t) / 255.0;
                ppm.push((color_dodge(ground, source) * 255.0).round() as u8);
            }
        }
    }
    Image::from_bytes(ImageFormat::Pnm, ppm)
        .to_image_data(empty_svg_renderer())
        .ok()
}

/// Returns the dodged card image for `ground` at a device-pixel size, baking it on first use.
pub(crate) fn dodged_ground(ground: CardGround, w: usize, h: usize) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<ImageCache<TextureKey, Arc<RenderImage>>>> = OnceLock::new();
    if w == 0 || h == 0 {
        return None;
    }
    let key = TextureKey {
        size: (
            w.next_multiple_of(WIDTH_STEP_PX).min(MAX_BAKED_W),
            h.min(MAX_BAKED_H),
        ),
        angle: ground.angle.to_bits(),
        from: rgb8(ground.from),
        to: rgb8(ground.to),
    };
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(ImageCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)))
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let now = Instant::now();
    if let Some(hit) = cache.get(&key, now) {
        return Some(Arc::clone(hit));
    }
    let built = bake(texture_luma()?, &key)?;
    cache.insert(key, Arc::clone(&built), now);
    Some(built)
}

/// Builds the texture layer, sized by its parent; it follows the pointer between the two grounds.
pub(crate) fn card_texture(rest: CardGround, hover: CardGround, theme: &Theme) -> Div {
    let paint = canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, _| {
            let ground = if hitbox.is_hovered(window) {
                hover
            } else {
                rest
            };
            let scale = window.scale_factor();
            let device = |v| (f32::from(v) * scale).round().max(0.0) as usize;
            if let Some(image) = dodged_ground(
                ground,
                device(bounds.size.width),
                device(bounds.size.height),
            ) {
                let corners = Corners::all(px(radius::PORTAL_SIDEBAR_AGENT_RADIUS));
                // A failed atlas upload leaves the plain card ground showing.
                let _ = window.paint_image(bounds, bounds, corners, image, 0, false);
            }
        },
    )
    .size_full();
    div()
        .size_full()
        .opacity(texture_opacity(theme))
        .child(paint.into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dragging the sidebar edge from its narrowest to its widest bakes every width on the way.
    #[test]
    fn a_sidebar_drag_does_not_keep_every_width() {
        let ground = CardGround {
            angle: 0.0,
            from: gpui::black(),
            to: gpui::white(),
        };
        let mut cache = ImageCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES);
        let start = Instant::now();
        let later = start + wings_ui::image_memory::KEEP_RECENT;
        for step in 0..MAX_CACHE_ENTRIES {
            let size = (512 + step * WIDTH_STEP_PX, 240);
            let image = dodged_ground(ground, size.0, size.1).expect("baked");
            cache.insert(step, image, start);
        }
        assert!(cache.bytes() > 4 * MAX_CACHE_BYTES);
        cache.trim(later);
        assert!(cache.bytes() <= MAX_CACHE_BYTES);
    }
}
