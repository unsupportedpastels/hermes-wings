//! Cyanotype `AgentOrb` sprite-sheet decoding, indexing, and `mix-blend-mode: lighten` tinting.
//!
//! Mirrors `519585b` `apps/desktop/src/components/ui/agent-orb.tsx`, `agent-orb.css`, and
//! `apps/desktop/src/store/portal-agent-avatar.ts`.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{AssetSource, Image, ImageFormat, RenderImage, Result, SharedString, SvgRenderer};
use wings_ui::image_memory::{PHOTO_PX, shrink};

/// Grid dimension (tiles per side) of the 16x16 `agent-avatars-sheet` atlas.
const ORB_GRID: usize = 16;
/// Edge length in pixels of each downscaled tile (`@2x` for a 32x32px avatar slot).
const ORB_TILE_PX: usize = 64;
/// Edge length in pixels of the full `16x16` decoded grayscale atlas (`1024x1024`).
const ORB_ATLAS_PX: usize = wings_ui::agent_sheet::SHEET_PX;
/// Default agent orb index (`avatar-031` -> 0-based index `30`).
const DEFAULT_AGENT_AVATAR_INDEX: u8 = 30;
/// Maximum number of tinted `(index, inverted, r, g, b)` orb frames retained in memory.
const MAX_ORB_CACHE_ENTRIES: usize = 128;

const FNV_OFFSET_BASIS: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;

type OrbCacheKey = (u8, bool, u8, u8, u8);

#[derive(Default)]
struct OrbCache {
    entries: HashMap<OrbCacheKey, Arc<RenderImage>>,
    order: VecDeque<OrbCacheKey>,
}

struct EmptyAssets;

impl AssetSource for EmptyAssets {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

pub(crate) fn empty_svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(EmptyAssets))
}

/// Cached inline raster avatar decoded before paint when valid to avoid async-decode flashes.
#[derive(Clone)]
pub(crate) enum CachedAvatarImage {
    Render(Arc<RenderImage>),
    Image(Arc<Image>),
}

impl CachedAvatarImage {
    pub(crate) fn into_source(self) -> gpui::ImageSource {
        match self {
            Self::Render(rendered) => gpui::ImageSource::Render(rendered),
            Self::Image(image) => gpui::ImageSource::Image(image),
        }
    }
}

/// Validates and synchronously decodes an inline raster avatar into a ready [`RenderImage`].
///
/// Rejects parsed dimensions outside `1..=max_dim`, animated/oversized containers, and decoded
/// multi-frame outputs; falls back to raw [`Image`] only for incomplete header-only test stubs.
pub(crate) fn decode_avatar_bytes(
    format: ImageFormat,
    raster_fmt: wings_ui::raster_guard::RasterFormat,
    bytes: Vec<u8>,
    max_dim: u32,
    max_decoded_bytes: u64,
) -> Option<CachedAvatarImage> {
    let has_header = wings_ui::raster_guard::parse_raster_dimensions(raster_fmt, &bytes).is_some();
    if has_header
        && !wings_ui::raster_guard::check_static_or_bounded_raster(
            &bytes,
            max_dim,
            max_decoded_bytes,
            false,
        )
    {
        return None;
    }
    let image = Image::from_bytes(format, bytes);
    if !has_header {
        return Some(CachedAvatarImage::Image(Arc::new(image)));
    }
    match image.to_image_data(empty_svg_renderer()) {
        Ok(rendered) => {
            let size = (rendered.frame_count() == 1).then(|| rendered.size(0))?;
            let dim_ok = |n| u32::try_from(i32::from(n)).is_ok_and(|d| (1..=max_dim).contains(&d));
            (dim_ok(size.width) && dim_ok(size.height))
                .then(|| CachedAvatarImage::Render(shrink(rendered, PHOTO_PX)))
        }
        Err(_) => Some(CachedAvatarImage::Image(Arc::new(image))),
    }
}

/// Parses a synced `BotMeta.shape` orb token (`orb:30` or `orb:30:inv`).
///
/// Matches `^orb:(\d{1,3})(:inv)?$` after trimming and accepts indices `0..=255`
/// (`519585b:portal-agent-avatar.ts:44-60`).
pub(crate) fn parse_orb_shape(raw: &str) -> Option<(u8, bool)> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("orb:")?;
    let (digits, inverted) = match rest.strip_suffix(":inv") {
        Some(head) => (head, true),
        None => (rest, false),
    };
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index: u8 = digits.parse().ok()?;
    Some((index, inverted))
}

/// Deterministic avatar index in `0..=255` for `profile` (`519585b:portal-agent-avatar.ts:71-86`).
///
/// Empty/whitespace, `"default"`, and `"hermes"` resolve to `30` (`avatar-031`); all other
/// trimmed profile keys hash their UTF-16 code units with 32-bit FNV-1a modulo `256`.
pub(crate) fn default_avatar_index_for(profile: &str) -> u8 {
    let key = profile.trim();
    if key.is_empty() || key == "default" || key == "hermes" {
        return DEFAULT_AGENT_AVATAR_INDEX;
    }
    let mut hash = FNV_OFFSET_BASIS;
    for unit in key.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    (hash & 0xff) as u8
}

/// Applies optional `filter: invert(1)` and `mix-blend-mode: lighten` with `mask_rgb`.
fn lighten_blend(gray: u8, inverted: bool, mask_rgb: (u8, u8, u8)) -> (u8, u8, u8) {
    let lifted = if inverted { 255 - gray } else { gray };
    (
        lifted.max(mask_rgb.0),
        lifted.max(mask_rgb.1),
        lifted.max(mask_rgb.2),
    )
}

fn build_orb_render_image(
    atlas: &[u8],
    index: u8,
    inverted: bool,
    mask_rgb: (u8, u8, u8),
) -> Option<Arc<RenderImage>> {
    // `agent-avatars-sheet.webp` already bakes in the `scale(1.07)` anti-bleed crop from
    // `agent-orb.css:27`; sample each `64x64` cell 1:1 (`scale = 1.00`) to avoid double-cropping.
    const HEADER: &[u8] = b"P6\n64 64\n255\n";
    let slot = usize::from(index);
    let tile_x = (slot % ORB_GRID) * ORB_TILE_PX;
    let tile_y = (slot / ORB_GRID) * ORB_TILE_PX;
    let mut ppm = Vec::with_capacity(HEADER.len() + ORB_TILE_PX * ORB_TILE_PX * 3);
    ppm.extend_from_slice(HEADER);
    for dy in 0..ORB_TILE_PX {
        let row_start = (tile_y + dy) * ORB_ATLAS_PX + tile_x;
        for dx in 0..ORB_TILE_PX {
            let (r, g, b) = lighten_blend(atlas[row_start + dx], inverted, mask_rgb);
            ppm.push(r);
            ppm.push(g);
            ppm.push(b);
        }
    }
    Image::from_bytes(ImageFormat::Pnm, ppm)
        .to_image_data(empty_svg_renderer())
        .ok()
}

/// Returns a cached `64x64` tinted [`RenderImage`] for the given orb index, invert flag, and RGB mask.
pub(crate) fn render_orb_image(
    index: u8,
    inverted: bool,
    mask_rgb: (u8, u8, u8),
) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<OrbCache>> = OnceLock::new();
    let key: OrbCacheKey = (index, inverted, mask_rgb.0, mask_rgb.1, mask_rgb.2);
    let mutex = CACHE.get_or_init(|| Mutex::new(OrbCache::default()));
    {
        let guard = mutex.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(hit) = guard.entries.get(&key) {
            return Some(Arc::clone(hit));
        }
    }
    let atlas = wings_ui::agent_sheet::gray()?;
    let built = build_orb_render_image(atlas, index, inverted, mask_rgb)?;
    let mut guard = mutex.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(hit) = guard.entries.get(&key) {
        return Some(Arc::clone(hit));
    }
    if guard.entries.len() >= MAX_ORB_CACHE_ENTRIES
        && let Some(oldest) = guard.order.pop_front()
    {
        guard.entries.remove(&oldest);
    }
    guard.entries.insert(key, Arc::clone(&built));
    guard.order.push_back(key);
    Some(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orb_shape_parser_default_hash_and_lighten_blend_match_portal() {
        assert_eq!(parse_orb_shape("orb:0"), Some((0, false)));
        assert_eq!(parse_orb_shape("orb:30"), Some((30, false)));
        assert_eq!(parse_orb_shape("orb:007"), Some((7, false)));
        assert_eq!(parse_orb_shape("orb:255:inv"), Some((255, true)));
        assert_eq!(parse_orb_shape("  orb:137:inv  "), Some((137, true)));
        for bad in [
            "",
            "orb",
            "orb:",
            "orb:256",
            "orb:999",
            "orb:1000",
            "orb:-1",
            "orb:12:invert",
            "orb:12:inv:extra",
            "ORB:12",
            "blobatar",
        ] {
            assert_eq!(parse_orb_shape(bad), None, "must reject {bad:?}");
        }

        assert_eq!(default_avatar_index_for(""), DEFAULT_AGENT_AVATAR_INDEX);
        assert_eq!(default_avatar_index_for("   "), DEFAULT_AGENT_AVATAR_INDEX);
        assert_eq!(
            default_avatar_index_for("default"),
            DEFAULT_AGENT_AVATAR_INDEX
        );
        assert_eq!(
            default_avatar_index_for("  default  "),
            DEFAULT_AGENT_AVATAR_INDEX
        );
        assert_eq!(
            default_avatar_index_for("hermes"),
            DEFAULT_AGENT_AVATAR_INDEX
        );
        // Cross-checked against JS 32-bit FNV-1a (`Math.imul`) over UTF-16 code units.
        assert_eq!(default_avatar_index_for("fable"), 137);
        assert_eq!(default_avatar_index_for("  fable  "), 137);
        assert_eq!(default_avatar_index_for("ped-operations"), 219);
        assert_eq!(default_avatar_index_for("scout"), 5);
        assert_eq!(default_avatar_index_for("bot-agent"), 66);
        assert_eq!(default_avatar_index_for("primary-agent"), 245);
        assert_eq!(default_avatar_index_for("secondary-agent"), 77);

        // Non-inverted lighten blend: max(gray, mask_rgb) per channel.
        assert_eq!(lighten_blend(0, false, (10, 120, 242)), (10, 120, 242));
        assert_eq!(lighten_blend(100, false, (10, 120, 242)), (100, 120, 242));
        assert_eq!(lighten_blend(200, false, (10, 120, 242)), (200, 200, 242));
        assert_eq!(lighten_blend(255, false, (10, 120, 242)), (255, 255, 255));
        // Inverted lighten blend: max(255 - gray, mask_rgb) per channel.
        assert_eq!(lighten_blend(0, true, (10, 120, 242)), (255, 255, 255));
        assert_eq!(lighten_blend(100, true, (10, 120, 242)), (155, 155, 242));
        assert_eq!(lighten_blend(255, true, (10, 120, 242)), (10, 120, 242));

        // Atlas decode + rendered BGRA frame verification + cache identity.
        let atlas = wings_ui::agent_sheet::gray().expect("bundled orb atlas must decode");
        assert_eq!(atlas.len(), ORB_ATLAS_PX * ORB_ATLAS_PX);
        let mask = (0, 122, 61);
        let first = render_orb_image(30, false, mask).expect("render normal orb");
        let cached = render_orb_image(30, false, mask).expect("cache hit orb");
        assert_eq!(first.id, cached.id);
        let size = first.size(0);
        assert_eq!(i32::from(size.width) as usize, ORB_TILE_PX);
        assert_eq!(i32::from(size.height) as usize, ORB_TILE_PX);
        let bgra = first.as_bytes(0).expect("rendered BGRA frame");
        assert_eq!(bgra.len(), ORB_TILE_PX * ORB_TILE_PX * 4);
        let tile_x = (30 % ORB_GRID) * ORB_TILE_PX;
        let tile_y = (30 / ORB_GRID) * ORB_TILE_PX;
        let sample_gray = atlas[(tile_y + 17) * ORB_ATLAS_PX + (tile_x + 29)];
        let (er, eg, eb) = lighten_blend(sample_gray, false, mask);
        let off = (17 * ORB_TILE_PX + 29) * 4;
        assert_eq!(
            (bgra[off], bgra[off + 1], bgra[off + 2], bgra[off + 3]),
            (eb, eg, er, 255)
        );

        let inv = render_orb_image(30, true, mask).expect("render inverted orb");
        assert_ne!(inv.id, first.id);
        let inv_bgra = inv.as_bytes(0).expect("inverted BGRA frame");
        let (ir, ig, ib) = lighten_blend(sample_gray, true, mask);
        assert_eq!(
            (
                inv_bgra[off],
                inv_bgra[off + 1],
                inv_bgra[off + 2],
                inv_bgra[off + 3]
            ),
            (ib, ig, ir, 255)
        );
    }
    /// A 1024 px photo would hold 4 MB for a 32 px picture.
    #[test]
    fn a_large_photo_is_kept_small() {
        const SHEET: &[u8] = include_bytes!("../assets/agent-avatars-sheet.webp");
        let webp = wings_ui::raster_guard::RasterFormat::Webp;
        let bytes = SHEET.to_vec();
        match decode_avatar_bytes(ImageFormat::Webp, webp, bytes, 4096, 64 << 20) {
            Some(CachedAvatarImage::Render(image)) => {
                assert_eq!(wings_ui::image_memory::decoded_bytes(&image), 256 * 256 * 4);
            }
            _ => panic!("the sheet decodes"),
        }
    }
}
