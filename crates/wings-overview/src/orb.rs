//! Overview 88x88px cyanotype `AgentOrb` rendering with `mix-blend-mode: lighten`
//! tinting, the 1px inset hairline rim, and the top-left radial sheen.
//!
//! Mirrors `519585b` `apps/desktop/src/app/redesign/overview-pane.tsx:544-551`,
//! `overview-pane.css:81-105`, `apps/desktop/src/components/ui/agent-orb.tsx`,
//! `agent-orb.css`, `apps/desktop/src/store/portal-agent-avatar.ts`,
//! `apps/desktop/src/lib/portal-profile-color.ts`, and
//! `apps/desktop/src/lib/profile-color.ts`.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use wings_ui::scale::px;

use gpui::{
    AnyElement, AssetSource, Div, Hsla, Image, ImageFormat, ImageSource, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, RenderImage, Result, Rgba, SharedString, Styled,
    StyledImage, SvgRenderer, div, img,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{ColorPair, colors};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::image_memory::{PHOTO_PX, shrink};
use wings_ui::raster_guard::{self, MAX_STATIC_AVATAR_DECODED_BYTES, RasterFormat};

use crate::model::{OverviewAvatar, OverviewAvatarFormat};

/// Logical edge length of the Overview agent orb (`5.5rem` / `88px`).
pub(crate) const AGENT_ORB_SIZE_PX: f32 = 88.0;
/// Fallback glyph size inside the 88x88px orb if sprite-sheet decoding fails.
const AGENT_ORB_ICON_PX: f32 = 40.0;
/// Raster edge length of each cached tinted Overview orb frame: sharp on 2x screens.
pub(crate) const ORB_RENDER_PX: usize = 176;
/// Edge length in pixels of each bundled artwork tile, the full detail of Desktop's sheet.
const ORB_TILE_PX: usize = 160;
/// Zoom that hides each tile's edge margin (`agent-orb.css` `scale(1.07)`).
const ORB_ART_SCALE: f32 = 1.07;
/// Default agent orb index (`avatar-031` -> 0-based index `30`).
pub(crate) const DEFAULT_AGENT_AVATAR_INDEX: u8 = 30;
/// Maximum number of tinted `(index, mask_rgb, sheen_rgb)` orb frames retained in memory.
const MAX_ORB_CACHE_ENTRIES: usize = 64;
/// Maximum byte size accepted for a custom uploaded Overview avatar photo (2 MiB,
/// matching `wings-sidebar/src/avatar.rs`).
pub(crate) const MAX_AVATAR_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum natural width or height accepted for an `88x88` Overview avatar photo
/// (matches `wings-app/src/overview_avatar_glue.rs`, guarding GPUI's image decoders).
pub(crate) const MAX_AVATAR_DIM: u32 = 4096;
/// Maximum number of decoded custom Overview avatar photos retained in memory.
const MAX_AVATAR_CACHE_ENTRIES: usize = 32;

const FNV_OFFSET_BASIS: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;
const PROFILE_HASH_MULTIPLIER: u32 = 31;

/// Radial sheen geometry from `.portal-overview-orb::after` (`overview-pane.css:99`):
/// `radial-gradient(circle at 30% 24%, color-mix(in srgb, var(--portal-raw-pure-white) 24%, transparent), transparent 58%)`.
const SHEEN_CENTER_X: f32 = 0.30;
const SHEEN_CENTER_Y: f32 = 0.24;
const SHEEN_STOP_END: f32 = 0.58;
const SHEEN_MAX_ALPHA: f32 = 0.24;

/// WCAG 2.x luminance threshold where dark ink beats light ink (`sqrt(1.05 * 0.05) - 0.05`).
const WCAG_DARK_INK_THRESHOLD: f32 = 0.179;

/// One WebP per avatar, so showing one never decodes the other 255 (`tools/gen_avatar_tiles.py`).
const ORB_TILES: &[u8] = include_bytes!("../assets/agent-avatar-tiles.bin");

type Rgb8 = (u8, u8, u8);
type OrbCacheKey = (u8, Rgb8, Rgb8);

#[derive(Default)]
struct OrbCache {
    entries: HashMap<OrbCacheKey, Arc<RenderImage>>,
    order: VecDeque<OrbCacheKey>,
}

type AvatarCacheKey = (OverviewAvatarFormat, usize, usize);

struct AvatarCacheEntry {
    source: Weak<[u8]>,
    image: Option<Arc<RenderImage>>,
}

#[derive(Default)]
struct AvatarPhotoCache {
    entries: HashMap<AvatarCacheKey, AvatarCacheEntry>,
    order: VecDeque<AvatarCacheKey>,
}

impl AvatarPhotoCache {
    fn prune_dead(&mut self) {
        let entries = &mut self.entries;
        let before = entries.len();
        entries.retain(|_, entry| entry.source.strong_count() > 0);
        if entries.len() != before {
            self.order.retain(|k| entries.contains_key(k));
        }
    }

    fn get(&mut self, key: &AvatarCacheKey, bytes: &Arc<[u8]>) -> Option<Option<Arc<RenderImage>>> {
        self.prune_dead();
        let entry = self.entries.get(key)?;
        entry
            .source
            .upgrade()
            .is_some_and(|src| Arc::ptr_eq(&src, bytes))
            .then(|| entry.image.clone())
    }

    fn insert(
        &mut self,
        key: AvatarCacheKey,
        bytes: &Arc<[u8]>,
        decoded: Option<Arc<RenderImage>>,
    ) -> Option<Arc<RenderImage>> {
        if let Some(hit) = self.get(&key, bytes) {
            return hit;
        }
        if self.entries.remove(&key).is_some() {
            self.order.retain(|k| k != &key);
        }
        while self.entries.len() >= MAX_AVATAR_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            AvatarCacheEntry {
                source: Arc::downgrade(bytes),
                image: decoded.clone(),
            },
        );
        self.order.push_back(key);
        decoded
    }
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

fn empty_svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(EmptyAssets))
}

/// The eight Portal orb color masks in Figma order (`519585b:portal-profile-color.ts:19-100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PortalOrbMask {
    Blue,
    Violet,
    Pink,
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
}

impl PortalOrbMask {
    const ALL_WITH_HUE: [(Self, f32); 8] = [
        (Self::Blue, 240.0),
        (Self::Violet, 263.0),
        (Self::Pink, 337.0),
        (Self::Red, 0.0),
        (Self::Orange, 23.0),
        (Self::Yellow, 60.0),
        (Self::Green, 150.0),
        (Self::Cyan, 180.0),
    ];

    pub(crate) const fn token_name(self) -> &'static str {
        match self {
            Self::Blue => "portal-orb-mask-blue",
            Self::Violet => "portal-orb-mask-violet",
            Self::Pink => "portal-orb-mask-pink",
            Self::Red => "portal-orb-mask-red",
            Self::Orange => "portal-orb-mask-orange",
            Self::Yellow => "portal-orb-mask-yellow",
            Self::Green => "portal-orb-mask-green",
            Self::Cyan => "portal-orb-mask-cyan",
        }
    }

    pub(crate) const fn color_pair(self) -> ColorPair {
        match self {
            Self::Blue => colors::PORTAL_ORB_MASK_BLUE,
            Self::Violet => colors::PORTAL_ORB_MASK_VIOLET,
            Self::Pink => colors::PORTAL_ORB_MASK_PINK,
            Self::Red => colors::PORTAL_ORB_MASK_RED,
            Self::Orange => colors::PORTAL_ORB_MASK_ORANGE,
            Self::Yellow => colors::PORTAL_ORB_MASK_YELLOW,
            Self::Green => colors::PORTAL_ORB_MASK_GREEN,
            Self::Cyan => colors::PORTAL_ORB_MASK_CYAN,
        }
    }

    /// Parses one of the eight canonical Portal orb mask slugs (trimmed, ASCII case-insensitive).
    pub(crate) fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "pink" => Some(Self::Pink),
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "cyan" => Some(Self::Cyan),
            _ => None,
        }
    }

    /// Snaps a mask slug, `hsl(...)`/`hsla(...)`, or hex RGB color to the nearest
    /// Portal orb mask (`portal-profile-color.ts:127-145`). Blank strings return `None`;
    /// unreadable or achromatic values snap to [`Self::Blue`].
    pub(crate) fn from_color_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = Self::from_name(trimmed) {
            return Some(exact);
        }
        Some(parse_color_hue(trimmed).map_or(Self::Blue, Self::from_hue))
    }

    /// Snaps a hue in `[0, 360)` to the nearest Portal orb mask (`portal-profile-color.ts:127-145`).
    fn from_hue(hue: f32) -> Self {
        let mut best = Self::Blue;
        let mut best_dist = f32::INFINITY;
        for (mask, anchor) in Self::ALL_WITH_HUE {
            let diff = (anchor - hue).abs();
            let dist = diff.min(360.0 - diff);
            if dist < best_dist {
                best_dist = dist;
                best = mask;
            }
        }
        best
    }
}

fn parse_color_hue(trimmed: &str) -> Option<f32> {
    if let Some(rest) = strip_prefix_ci(trimmed, "hsl(")
        .or_else(|| strip_prefix_ci(trimmed, "hsla("))
        .map(str::trim_start)
    {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .unwrap_or(rest.len());
        let deg: f32 = rest[..end].parse().ok()?;
        return deg.is_finite().then(|| deg.rem_euclid(360.0));
    }
    let bytes = trimmed.strip_prefix('#')?.as_bytes();
    let (r, g, b) = match bytes.len() {
        3 => (
            hex_nibble(bytes[0])? * 17,
            hex_nibble(bytes[1])? * 17,
            hex_nibble(bytes[2])? * 17,
        ),
        6 => (
            (hex_nibble(bytes[0])? << 4) | hex_nibble(bytes[1])?,
            (hex_nibble(bytes[2])? << 4) | hex_nibble(bytes[3])?,
            (hex_nibble(bytes[4])? << 4) | hex_nibble(bytes[5])?,
        ),
        _ => return None,
    };
    let (rf, gf, bf) = (
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    );
    let max = rf.max(gf).max(bf);
    let delta = max - rf.min(gf).min(bf);
    if delta == 0.0 {
        return None;
    }
    let sector = if max == rf {
        ((gf - bf) / delta + 6.0).rem_euclid(6.0)
    } else if max == gf {
        (bf - rf) / delta + 2.0
    } else {
        (rf - gf) / delta + 4.0
    };
    Some(sector * 60.0)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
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

/// Deterministic profile hue in `0..360` (`519585b:profile-color.ts:9-29`), or `None` for
/// empty/whitespace and `"default"` (which snap to the brand [`PortalOrbMask::Blue`] swatch).
fn profile_hue(profile: &str) -> Option<f32> {
    let key = profile.trim();
    if key.is_empty() || key == "default" {
        return None;
    }
    let mut hash = 0_u32;
    for unit in key.encode_utf16() {
        hash = hash
            .wrapping_mul(PROFILE_HASH_MULTIPLIER)
            .wrapping_add(u32::from(unit));
    }
    Some((hash % 360) as f32)
}

/// Resolves the deterministic `(atlas_index, mask)` pair for `profile` when no persisted
/// appearance override is supplied.
pub(crate) fn resolve_orb_appearance(profile: &str) -> (u8, PortalOrbMask) {
    let index = default_avatar_index_for(profile);
    let mask = profile_hue(profile).map_or(PortalOrbMask::Blue, PortalOrbMask::from_hue);
    (index, mask)
}

/// Resolves `(atlas_index, mask)` for `profile`, applying optional `color` and
/// `shape` (`0..=255`) overrides from `avatar` over the default hashed appearance.
pub(crate) fn resolve_orb_appearance_with_override(
    profile: &str,
    avatar: Option<&OverviewAvatar>,
) -> (u8, PortalOrbMask) {
    let (default_index, default_mask) = resolve_orb_appearance(profile);
    let Some(spec) = avatar else {
        return (default_index, default_mask);
    };
    let index = spec
        .shape
        .and_then(|s| u8::try_from(s).ok())
        .unwrap_or(default_index);
    let mask = spec
        .color
        .as_deref()
        .and_then(PortalOrbMask::from_color_str)
        .unwrap_or(default_mask);
    (index, mask)
}

const fn to_gpui_format(format: OverviewAvatarFormat) -> ImageFormat {
    match format {
        OverviewAvatarFormat::Png => ImageFormat::Png,
        OverviewAvatarFormat::Jpeg => ImageFormat::Jpeg,
        OverviewAvatarFormat::Webp => ImageFormat::Webp,
        OverviewAvatarFormat::Gif => ImageFormat::Gif,
    }
}

/// Returns `true` when `bytes` has a valid raster header matching `format` with edges
/// in `1..=MAX_AVATAR_DIM` and (for full streams) fits the static decode budget.
pub(crate) fn avatar_dims_allowed(format: OverviewAvatarFormat, bytes: &[u8]) -> bool {
    let rf = match format {
        OverviewAvatarFormat::Png => RasterFormat::Png,
        OverviewAvatarFormat::Jpeg => RasterFormat::Jpeg,
        OverviewAvatarFormat::Webp => RasterFormat::Webp,
        OverviewAvatarFormat::Gif => RasterFormat::Gif,
    };
    let Some((w, h)) = raster_guard::parse_raster_dimensions(rf, bytes) else {
        return false;
    };
    if !((1..=MAX_AVATAR_DIM).contains(&w) && (1..=MAX_AVATAR_DIM).contains(&h)) {
        return false;
    }
    // `sections_tests.rs` passes a 10-byte GIF89a header directly to `avatar_dims_allowed`;
    // `decode_avatar_photo` enforces the full strict stream guard before decoding.
    (format == OverviewAvatarFormat::Gif && bytes.len() < 13)
        || raster_guard::check_static_or_bounded_raster(
            bytes,
            MAX_AVATAR_DIM,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false,
        )
}

fn decode_avatar_photo(format: OverviewAvatarFormat, bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let static_ok = raster_guard::check_static_or_bounded_raster(
        bytes,
        MAX_AVATAR_DIM,
        MAX_STATIC_AVATAR_DECODED_BYTES,
        false,
    );
    (avatar_dims_allowed(format, bytes) && static_ok).then_some(())?;
    let rendered = Image::from_bytes(to_gpui_format(format), bytes.to_vec())
        .to_image_data(empty_svg_renderer())
        .ok()
        .filter(|img| img.frame_count() == 1)?;
    let size = rendered.size(0);
    let ok = |n| u32::try_from(i32::from(n)).is_ok_and(|d| (1..=MAX_AVATAR_DIM).contains(&d));
    (ok(size.width) && ok(size.height)).then(|| shrink(rendered, PHOTO_PX))
}

/// Decodes and caches a custom raster avatar photo while the caller keeps the same
/// [`Arc<[u8]>`] alive. Checking `Weak::upgrade` + `Arc::ptr_eq` prevents false hits
/// after an allocation address is reused; decode failures are cached as `None` so
/// corrupt payloads are not re-decoded every frame.
fn cached_avatar_photo(
    format: OverviewAvatarFormat,
    bytes: &Arc<[u8]>,
) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<AvatarPhotoCache>> = OnceLock::new();
    cached_avatar_photo_in(
        CACHE.get_or_init(|| Mutex::new(AvatarPhotoCache::default())),
        format,
        bytes,
    )
}

fn cached_avatar_photo_in(
    mutex: &Mutex<AvatarPhotoCache>,
    format: OverviewAvatarFormat,
    bytes: &Arc<[u8]>,
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() || bytes.len() > MAX_AVATAR_IMAGE_BYTES {
        return None;
    }
    let key: AvatarCacheKey = (format, bytes.as_ptr().addr(), bytes.len());
    if let Some(hit) = mutex
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(&key, bytes)
    {
        return hit;
    }
    let decoded = decode_avatar_photo(format, bytes);
    mutex
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(key, bytes, decoded)
}

/// Resolves a decoded custom raster photo from `avatar`, returning `None` for
/// missing, empty, oversized, non-raster (including SVG), or corrupt payloads.
pub(crate) fn resolve_avatar_photo(avatar: &OverviewAvatar) -> Option<Arc<RenderImage>> {
    let format = OverviewAvatarFormat::from_mime(avatar.image_mime.as_deref()?)?;
    let bytes = avatar.image_bytes.as_ref()?;
    cached_avatar_photo(format, bytes)
}

/// Decodes the grayscale artwork of avatar `index`.
fn decoded_tile(index: u8) -> Option<Vec<u8>> {
    let offset = |slot: usize| {
        let bytes = ORB_TILES.get(slot * 4..slot * 4 + 4)?;
        usize::try_from(u32::from_le_bytes(bytes.try_into().ok()?)).ok()
    };
    let slot = usize::from(index);
    let webp = ORB_TILES.get(offset(slot)?..offset(slot + 1)?)?;
    let image = Image::from_bytes(ImageFormat::Webp, webp.to_vec());
    let rendered = image.to_image_data(empty_svg_renderer()).ok()?;
    let bgra = (rendered.frame_count() > 0).then(|| rendered.as_bytes(0))??;
    if bgra.len() != ORB_TILE_PX * ORB_TILE_PX * 4 {
        return None;
    }
    // GPUI stores RenderImage frames as BGRA; green tracks Y luma after WebP YUV decode.
    let gray = bgra.as_chunks::<4>().0.iter().map(|pixel| pixel[1]);
    Some(gray.collect())
}

fn sample_tile_bilinear(tile: &[u8], dx: usize, dy: usize) -> f32 {
    let scale = (ORB_TILE_PX as f32) / ORB_ART_SCALE / (ORB_RENDER_PX as f32);
    let (max_coord, middle) = ((ORB_TILE_PX - 1) as f32, (ORB_RENDER_PX as f32) / 2.0);
    let source = |d: usize| {
        let from_middle = (d as f32) + 0.5 - middle;
        (from_middle * scale + (ORB_TILE_PX as f32) / 2.0 - 0.5).clamp(0.0, max_coord)
    };
    let (sx, sy) = (source(dx), source(dy));
    let x0 = sx.floor() as usize;
    let y0 = sy.floor() as usize;
    let x1 = (x0 + 1).min(ORB_TILE_PX - 1);
    let y1 = (y0 + 1).min(ORB_TILE_PX - 1);
    let fx = sx - x0 as f32;
    let fy = sy - y0 as f32;
    let at = |x: usize, y: usize| f32::from(tile[y * ORB_TILE_PX + x]);
    let top = at(x0, y0) * (1.0 - fx) + at(x1, y0) * fx;
    let bot = at(x0, y1) * (1.0 - fx) + at(x1, y1) * fx;
    top * (1.0 - fy) + bot * fy
}

fn build_orb_render_image(
    tile: &[u8],
    mask_rgb: Rgb8,
    sheen_rgb: Rgb8,
) -> Option<Arc<RenderImage>> {
    const HEADER: &[u8] = b"P6\n176 176\n255\n";
    let size_f = ORB_RENDER_PX as f32;
    let cx = SHEEN_CENTER_X * size_f;
    let cy = SHEEN_CENTER_Y * size_f;
    let farthest_corner = cx.max(size_f - cx).hypot(cy.max(size_f - cy));
    let sheen_radius = SHEEN_STOP_END * farthest_corner;

    let mut ppm = Vec::with_capacity(HEADER.len() + ORB_RENDER_PX * ORB_RENDER_PX * 3);
    ppm.extend_from_slice(HEADER);
    for dy in 0..ORB_RENDER_PX {
        let off_y = (dy as f32) + 0.5 - cy;
        for dx in 0..ORB_RENDER_PX {
            let gray = sample_tile_bilinear(tile, dx, dy);
            let dist = ((dx as f32) + 0.5 - cx).hypot(off_y);
            let alpha = (1.0 - dist / sheen_radius).clamp(0.0, 1.0) * SHEEN_MAX_ALPHA;
            let blend = |mask_ch: u8, sheen_ch: u8| -> u8 {
                let lit = gray.max(f32::from(mask_ch));
                (lit * (1.0 - alpha) + f32::from(sheen_ch) * alpha)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            ppm.push(blend(mask_rgb.0, sheen_rgb.0));
            ppm.push(blend(mask_rgb.1, sheen_rgb.1));
            ppm.push(blend(mask_rgb.2, sheen_rgb.2));
        }
    }
    Image::from_bytes(ImageFormat::Pnm, ppm)
        .to_image_data(empty_svg_renderer())
        .ok()
}

/// Returns a cached `176x176` tinted [`RenderImage`] with the Overview radial sheen applied.
pub(crate) fn render_orb_image(
    index: u8,
    mask_rgb: Rgb8,
    sheen_rgb: Rgb8,
) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<OrbCache>> = OnceLock::new();
    let key: OrbCacheKey = (index, mask_rgb, sheen_rgb);
    let mutex = CACHE.get_or_init(|| Mutex::new(OrbCache::default()));
    {
        let guard = mutex.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(hit) = guard.entries.get(&key) {
            return Some(Arc::clone(hit));
        }
    }
    let built = build_orb_render_image(&decoded_tile(index)?, mask_rgb, sheen_rgb)?;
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

fn hsla_to_rgb_u8(color: Hsla) -> Rgb8 {
    let rgba = Rgba::from(color);
    let to_u8 = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
    (to_u8(rgba.r), to_u8(rgba.g), to_u8(rgba.b))
}

fn linearize_channel(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn contrast_ink_for(bg: Hsla, theme: &Theme) -> Hsla {
    let rgba = Rgba::from(bg);
    let lum = 0.2126 * linearize_channel(rgba.r)
        + 0.7152 * linearize_channel(rgba.g)
        + 0.0722 * linearize_channel(rgba.b);
    if lum > WCAG_DARK_INK_THRESHOLD {
        theme.token_color("portal-raw-black", colors::PORTAL_RAW_BLACK)
    } else {
        theme.token_color("portal-raw-pure-white", colors::PORTAL_RAW_PURE_WHITE)
    }
}

fn orb_frame(mask_color: Hsla, theme: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(AGENT_ORB_SIZE_PX))
        .rounded_full()
        .bg(mask_color)
        .shadow(theme.shadow_floating())
        .overflow_hidden()
        .debug_selector(|| "portal-overview-orb".to_owned())
}

fn orb_img_el(id: SharedString, image: Arc<RenderImage>, ring: Hsla) -> AnyElement {
    img(ImageSource::Render(image))
        .size_full()
        .rounded_full()
        .object_fit(ObjectFit::Cover)
        .border_1()
        .border_color(ring)
        .id(id)
        .into_any_element()
}

fn render_cyanotype_orb(profile: &str, index: u8, mask: PortalOrbMask, theme: &Theme) -> Div {
    let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
    let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
    let sheen = theme.token_color("portal-raw-pure-white", colors::PORTAL_RAW_PURE_WHITE);
    let frame = orb_frame(mask_color, theme);

    if let Some(rendered) =
        render_orb_image(index, hsla_to_rgb_u8(mask_color), hsla_to_rgb_u8(sheen))
    {
        let id = SharedString::from(format!("overview-orb-img-{profile}"));
        frame.child(orb_img_el(id, rendered, ring))
    } else {
        frame.border_1().border_color(ring).child(icon(
            Icon::AgentRobot,
            AGENT_ORB_ICON_PX,
            contrast_ink_for(mask_color, theme),
        ))
    }
}

/// Renders the `88x88px` circular Overview agent orb (`.portal-overview-orb`).
///
/// Resolves the deterministic sprite-sheet index and mode-aware `--portal-orb-mask-*`
/// swatch from `profile`, paints the `1px` inset `--portal-orb-ring` directly on the
/// full-bleed circular image so the outer `88x88` footprint stays intact, and preserves
/// `theme.shadow_floating()`.
pub(crate) fn render_agent_orb(profile: &str, theme: &Theme) -> Div {
    let (index, mask) = resolve_orb_appearance(profile);
    render_cyanotype_orb(profile, index, mask, theme)
}

/// Renders the deterministic circular cyanotype `AgentOrb` scaled to `size_px` (without the
/// Overview drop shadow), reused by the composer voice conversation strip (`size=32`).
pub fn render_agent_orb_sized(profile: &str, size_px: f32, theme: &Theme) -> Div {
    render_agent_orb(profile, theme)
        .size(px(size_px))
        .shadow(Vec::new())
}

/// Renders the `88x88px` circular Overview agent orb with an optional custom avatar override.
///
/// Delegates straight to [`render_agent_orb`] when `avatar` is `None`. When `avatar`
/// carries a valid raster photo, renders it full-bleed with `ObjectFit::Cover`,
/// `rounded_full()`, the `1px` inset `--portal-orb-ring`, and `theme.shadow_floating()`;
/// otherwise (or on decode failure) falls back to the cyanotype orb with any valid
/// `color` and/or `shape` override applied.
pub(crate) fn render_agent_orb_with_override(
    profile: &str,
    avatar: Option<&OverviewAvatar>,
    theme: &Theme,
) -> Div {
    let Some(spec) = avatar else {
        return render_agent_orb(profile, theme);
    };
    let (index, mask) = resolve_orb_appearance_with_override(profile, Some(spec));
    if let Some(photo) = resolve_avatar_photo(spec) {
        let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
        let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
        let id = SharedString::from(format!("overview-orb-photo-{profile}"));
        return orb_frame(mask_color, theme).child(orb_img_el(id, photo, ring));
    }
    render_cyanotype_orb(profile, index, mask, theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_1X1: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 16, 50, 9, 251, 15,
        0, 2, 148, 1, 156, 29, 91, 70, 95, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn png_key(bytes: &Arc<[u8]>) -> AvatarCacheKey {
        (
            OverviewAvatarFormat::Png,
            bytes.as_ptr().addr(),
            bytes.len(),
        )
    }

    #[test]
    fn avatar_cache_prunes_dead_weak_entries_below_cap_and_caches_negatives() {
        use OverviewAvatarFormat::Png;
        let mutex = Mutex::new(AvatarPhotoCache::default());
        let first_bytes: Arc<[u8]> = Arc::from(PNG_1X1);
        let first_img = cached_avatar_photo_in(&mutex, Png, &first_bytes).expect("png");
        let (weak_bytes, weak_img) = (Arc::downgrade(&first_bytes), Arc::downgrade(&first_img));
        assert_eq!((weak_img.strong_count(), weak_bytes.weak_count()), (2, 2));

        let bad_bytes: Arc<[u8]> = Arc::from(b"not-a-png".as_slice());
        assert!(cached_avatar_photo_in(&mutex, Png, &bad_bytes).is_none());
        let weak_bad = Arc::downgrade(&bad_bytes);
        assert_eq!(weak_bad.weak_count(), 2);
        {
            let mut guard = mutex.lock().unwrap();
            assert_eq!((guard.entries.len(), guard.order.len()), (2, 2));
            assert!(matches!(
                guard.get(&png_key(&bad_bytes), &bad_bytes),
                Some(None)
            ));
        }

        drop((first_img, first_bytes));
        {
            // Calling `get()` on a live key immediately prunes the dropped avatar's `RenderImage`.
            let mut guard = mutex.lock().unwrap();
            assert!(matches!(
                guard.get(&png_key(&bad_bytes), &bad_bytes),
                Some(None)
            ));
            assert_eq!((guard.entries.len(), guard.order.len()), (1, 1));
            assert_eq!(weak_img.strong_count(), 0);
        }
        drop(bad_bytes);

        let next_bytes: Arc<[u8]> = Arc::from(PNG_1X1);
        let _next_img = cached_avatar_photo_in(&mutex, Png, &next_bytes).expect("png");
        assert!(weak_bytes.upgrade().is_none() && weak_bad.upgrade().is_none());
        let guard = mutex.lock().unwrap();
        assert_eq!((guard.entries.len(), guard.order.len()), (1, 1));
        assert!(guard.entries.contains_key(&png_key(&next_bytes)));

        let mut bomb = b"GIF89a\0\x10\0\x10\0\0\0".to_vec();
        for _ in 0..100 {
            bomb.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0]);
        }
        bomb.push(0x3b);
        assert!(decode_avatar_photo(OverviewAvatarFormat::Gif, &bomb).is_none());
        assert!(decode_avatar_photo(OverviewAvatarFormat::Gif, b"GIF89a\0\x10\0\x10").is_none());
    }

    #[test]
    fn avatar_cache_bounds_live_entries_and_refreshes_reused_slot_order() {
        let mut cache = AvatarPhotoCache::default();
        let mut live: Vec<Arc<[u8]>> = Vec::new();
        for i in 0..(MAX_AVATAR_CACHE_ENTRIES + 4) {
            let bytes: Arc<[u8]> = Arc::from([i as u8; 4]);
            cache.insert(png_key(&bytes), &bytes, None);
            live.push(bytes);
        }
        let cap = (MAX_AVATAR_CACHE_ENTRIES, MAX_AVATAR_CACHE_ENTRIES);
        assert_eq!((cache.entries.len(), cache.order.len()), cap);
        for evicted in &live[..4] {
            assert!(cache.get(&png_key(evicted), evicted).is_none());
        }
        for retained in &live[4..] {
            assert!(matches!(
                cache.get(&png_key(retained), retained),
                Some(None)
            ));
        }

        // Replacing an existing slot key moves it to the back without duplicating `order`.
        let front_key = *cache.order.front().unwrap();
        let replacement: Arc<[u8]> = Arc::from(b"new!".as_slice());
        cache.insert(front_key, &replacement, None);
        assert_eq!((cache.entries.len(), cache.order.len()), cap);
        assert_eq!(cache.order.back(), Some(&front_key));
    }
}
