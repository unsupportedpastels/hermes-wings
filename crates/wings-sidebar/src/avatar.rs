//! Agent avatar mask resolution, safe image decoding, and circular tile rendering.
//!
//! Mirrors `519585b` `portal-profile-color.ts` (eight `--portal-orb-mask-*` swatches
//! snapped by hue), `profile-color.ts` (deterministic per-profile hue hash),
//! `portal-agent-avatar.ts` (strict raster `data:image/*;base64,` check),
//! and `agent-orb.css` (circular clipping with `--portal-orb-ring`).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::OnceLock;
use wings_ui::scale::px;

use gpui::{
    AnyElement, Div, Hsla, ImageFormat, ImageSource, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Resource, Rgba, SharedString, SharedUri, Styled, StyledImage, div, img,
    prelude::FluentBuilder, relative,
};
use wings_icons::generated::Icon;
use wings_tokens::generated::{ColorPair, colors, radius, spacing};
use wings_ui::Theme;
use wings_ui::icon::icon;
use wings_ui::raster_guard::{MAX_STATIC_AVATAR_DECODED_BYTES, RasterFormat};

use crate::model::{AgentAvatarSpec, AgentCardModel};

#[path = "orb.rs"]
pub(crate) mod orb;
use orb::CachedAvatarImage;
pub(crate) use orb::empty_svg_renderer;

/// Size of the icon glyph centered inside the 32x32px agent tile.
pub(crate) const AGENT_TILE_ICON_PX: f32 = 18.0;
/// Size of an emoji glyph centered inside the 32x32px agent tile.
const AGENT_TILE_EMOJI_PX: f32 = 16.0;
/// Maximum decoded byte size accepted for an inline raster `data:image/` avatar.
const MAX_AVATAR_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum natural width or height accepted for an inline raster avatar photo
/// (guards GPUI's downstream image decoders against huge decompression bombs).
pub(crate) const MAX_AVATAR_DIM: u32 = 4096;
/// Maximum encoded base64 payload length for [`MAX_AVATAR_IMAGE_BYTES`].
const MAX_AVATAR_BASE64_BYTES: usize = MAX_AVATAR_IMAGE_BYTES.div_ceil(3) * 4;
/// Maximum decoded/negative-cached inline `data:image/*;base64,` avatars retained per thread.
const MAX_AVATAR_IMAGE_CACHE_ENTRIES: usize = 64;
/// WCAG 2.x luminance threshold where black text beats white text (`sqrt(1.05 * 0.05) - 0.05`).
const WCAG_DARK_INK_THRESHOLD: f32 = 0.179;
/// Multiplier used by `519585b:profile-color.ts:9-17` to hash UTF-16 profile keys.
const PROFILE_HASH_MULTIPLIER: u32 = 31;

/// The eight Portal orb color masks (`519585b:portal-profile-color.ts:19-100`).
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

    pub(crate) fn from_id(raw: &str) -> Option<Self> {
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

    /// Snaps a hue in `[0, 360)` to the nearest Portal orb mask (`portal-profile-color.ts:127-145`).
    pub(crate) fn from_hue(hue: f32) -> Self {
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

    /// Snaps a mask ID, `hsl(...)`/`hsla(...)`, or `#rgb`/`#rrggbb` color to the nearest
    /// Portal orb mask (`portal-profile-color.ts:127-145`). Unreadable hues return `Blue`.
    pub(crate) fn from_color_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(exact) = Self::from_id(trimmed) {
            return Some(exact);
        }
        let Some(hue) = parse_color_hue(trimmed) else {
            return Some(Self::Blue);
        };
        Some(Self::from_hue(hue))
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
    let hex = trimmed.strip_prefix('#')?;
    let bytes = hex.as_bytes();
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

/// Deterministic [`PortalOrbMask`] for `profile` when no persisted color override is set.
pub(crate) fn default_orb_mask_for(profile: &str) -> PortalOrbMask {
    profile_hue(profile).map_or(PortalOrbMask::Blue, PortalOrbMask::from_hue)
}

/// Resolves the optional Portal orb mask from `mask_id` (preferred) or `color_key`.
pub(crate) fn resolve_avatar_mask(spec: &AgentAvatarSpec) -> Option<PortalOrbMask> {
    spec.mask_id
        .as_deref()
        .and_then(PortalOrbMask::from_id)
        .or_else(|| {
            spec.color_key
                .as_deref()
                .and_then(PortalOrbMask::from_color_str)
        })
}

/// Resolves the effective [`PortalOrbMask`] for an orb tile, falling back to `profile`'s
/// hashed hue mask (`519585b:portal-agent-avatar.ts:276-282`) when `spec` supplies no override.
pub(crate) fn resolve_orb_mask(profile: &str, spec: Option<&AgentAvatarSpec>) -> PortalOrbMask {
    spec.and_then(resolve_avatar_mask)
        .unwrap_or_else(|| default_orb_mask_for(profile))
}

/// Resolves the mapped generated [`Icon`] for `spec`, defaulting to [`Icon::AgentRobot`].
pub(crate) fn resolve_avatar_icon(spec: Option<&AgentAvatarSpec>) -> Icon {
    let Some(raw) = spec.and_then(|s| s.icon_name.as_deref()).map(str::trim) else {
        return Icon::AgentRobot;
    };
    if raw.is_empty() {
        return Icon::AgentRobot;
    }
    let normalized: String = raw
        .chars()
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    Icon::from_name(&normalized).unwrap_or(Icon::AgentRobot)
}

fn trimmed_emoji(spec: Option<&AgentAvatarSpec>) -> Option<String> {
    spec.and_then(|s| s.emoji.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(|s| s.chars().take(16).collect())
}

type AvatarImageCacheKey = (usize, u64, u64);

#[derive(Default)]
struct AvatarImageCache {
    entries: HashMap<AvatarImageCacheKey, Option<CachedAvatarImage>>,
    order: VecDeque<AvatarImageCacheKey>,
}

impl AvatarImageCache {
    fn get_or_insert_with(
        &mut self,
        key: AvatarImageCacheKey,
        decode: impl FnOnce() -> Option<CachedAvatarImage>,
    ) -> Option<CachedAvatarImage> {
        if let Some(hit) = self.entries.get(&key) {
            return hit.clone();
        }
        let value = decode();
        while self.entries.len() >= MAX_AVATAR_IMAGE_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, value.clone());
        self.order.push_back(key);
        value
    }
}

fn avatar_image_cache_key(trimmed: &str) -> AvatarImageCacheKey {
    static HASHERS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    let (h0, h1) = HASHERS.get_or_init(|| (RandomState::new(), RandomState::new()));
    let bytes = trimmed.as_bytes();
    (bytes.len(), h0.hash_one(bytes), h1.hash_one(bytes))
}

thread_local! {
    static AVATAR_IMAGE_CACHE: RefCell<AvatarImageCache> = RefCell::new(AvatarImageCache::default());
}

fn decode_avatar_data_image(
    format: ImageFormat,
    raster_fmt: RasterFormat,
    payload: &str,
) -> Option<CachedAvatarImage> {
    let bytes = decode_base64_bounded(payload, MAX_AVATAR_IMAGE_BYTES)?;
    if bytes.is_empty() {
        return None;
    }
    orb::decode_avatar_bytes(
        format,
        raster_fmt,
        bytes,
        MAX_AVATAR_DIM,
        MAX_STATIC_AVATAR_DECODED_BYTES,
    )
}

/// Decodes a safe raster `data:image/*;base64,` URL or validates an `http://`/`https://` URL.
///
/// Rejects `file://`, `javascript:`, `data:image/svg+xml`, `data:text/html`, whitespace,
/// control characters, empty payloads, payloads above [`MAX_AVATAR_IMAGE_BYTES`], parsed
/// raster dimensions outside `1..=MAX_AVATAR_DIM`, and animated GIF/WebP payloads.
/// Inline `data:` results are cached per thread in a bounded FIFO (64 entries) so repeated
/// renders avoid re-decoding base64 and re-hashing up to 2 MiB inside `Image::from_bytes`.
pub(crate) fn parse_avatar_image(raw: &str) -> Option<ImageSource> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    if let Some(after_data) = strip_prefix_ci(trimmed, "data:") {
        let (header, payload) = after_data.split_once(',')?;
        let (format, raster_fmt) = if header.eq_ignore_ascii_case("image/png;base64") {
            (ImageFormat::Png, RasterFormat::Png)
        } else if header.eq_ignore_ascii_case("image/jpeg;base64")
            || header.eq_ignore_ascii_case("image/jpg;base64")
        {
            (ImageFormat::Jpeg, RasterFormat::Jpeg)
        } else if header.eq_ignore_ascii_case("image/webp;base64") {
            (ImageFormat::Webp, RasterFormat::Webp)
        } else if header.eq_ignore_ascii_case("image/gif;base64") {
            (ImageFormat::Gif, RasterFormat::Gif)
        } else {
            return None;
        };
        if payload.is_empty() || payload.len() > MAX_AVATAR_BASE64_BYTES {
            return None;
        }
        let key = avatar_image_cache_key(trimmed);
        let cached = AVATAR_IMAGE_CACHE.with(|cache| {
            cache.borrow_mut().get_or_insert_with(key, || {
                decode_avatar_data_image(format, raster_fmt, payload)
            })
        })?;
        return Some(cached.into_source());
    }
    let rest =
        strip_prefix_ci(trimmed, "https://").or_else(|| strip_prefix_ci(trimmed, "http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(ImageSource::Resource(Resource::Uri(SharedUri::from(
        trimmed.to_owned(),
    ))))
}

fn decode_base64_bounded(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let decoded_len = (bytes.len() / 4) * 3 - pad;
    if decoded_len > max_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(decoded_len);
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == bytes.len() / 4;
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if (c_pad && !d_pad) || ((c_pad || d_pad) && !is_last) {
            return None;
        }
        let c = if c_pad { 0 } else { b64_val(chunk[2])? };
        let d = if d_pad { 0 } else { b64_val(chunk[3])? };
        let triple =
            (u32::from(a) << 18) | (u32::from(b) << 12) | (u32::from(c) << 6) | u32::from(d);
        out.push(((triple >> 16) & 0xff) as u8);
        if !c_pad {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if !d_pad {
            out.push((triple & 0xff) as u8);
        }
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn linearize_channel(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Picks readable dark or light token ink over a resolved mask fill using WCAG luminance.
pub(crate) fn contrast_ink_for(bg: Hsla, theme: &Theme) -> Hsla {
    let rgba = Rgba::from(bg);
    let lum = 0.2126 * linearize_channel(rgba.r)
        + 0.7152 * linearize_channel(rgba.g)
        + 0.0722 * linearize_channel(rgba.b);
    if lum > WCAG_DARK_INK_THRESHOLD {
        theme.color(colors::PORTAL_RAW_BLACK)
    } else {
        theme.color(colors::PORTAL_RAW_PURE_WHITE)
    }
}

/// Resolves `(background, foreground, optional_border)` for an agent card's circular avatar tile.
///
/// Covers non-orb resting/fallback tiles (empty-profile default robot, emoji, icon, and image
/// loading/error fallback). [`render_agent_avatar_tile`] overrides `bg` and `border` for
/// [`AvatarContentKind::Orb`] using [`resolve_orb_mask`].
pub(crate) fn avatar_tile_colors(
    agent: &AgentCardModel,
    spec: Option<&AgentAvatarSpec>,
    theme: &Theme,
) -> (Hsla, Hsla, Option<Hsla>) {
    if let Some(mask) = spec.and_then(resolve_avatar_mask) {
        let bg = theme.token_color(mask.token_name(), mask.color_pair());
        let fg = contrast_ink_for(bg, theme);
        let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
        return (bg, fg, Some(ring));
    }
    let use_brand_tile = agent.selected || agent.is_bot;
    if use_brand_tile {
        (theme.brand(), theme.text_on_brand(), None)
    } else {
        (
            theme.control(),
            theme.text_secondary(),
            Some(theme.border_hairline()),
        )
    }
}

/// Which foreground content family an avatar spec resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AvatarContentKind {
    Image,
    Emoji(String),
    Orb { index: u8, inverted: bool },
    Icon(Icon),
    DefaultRobot,
}

impl AvatarContentKind {
    const fn mode_tag(&self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Emoji(_) => "emoji",
            Self::Orb { .. } => "orb",
            Self::Icon(_) => "icon",
            Self::DefaultRobot => "default",
        }
    }

    fn fallback_parts(&self) -> (Option<&str>, Icon) {
        match self {
            Self::Emoji(text) => (Some(text.as_str()), Icon::AgentRobot),
            Self::Icon(glyph) => (None, *glyph),
            Self::Image | Self::Orb { .. } | Self::DefaultRobot => (None, Icon::AgentRobot),
        }
    }
}

fn resolve_orb_spec(profile: &str, spec: &AgentAvatarSpec) -> Option<(u8, bool)> {
    let icon_raw = spec
        .icon_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mask_raw = spec
        .mask_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let icon_is_orb_token = icon_raw.is_some_and(|s| s.starts_with("orb:"));
    let mask_is_orb_token = mask_raw.is_some_and(|s| s.starts_with("orb:"));
    let icon_is_default_orb = icon_raw.is_none_or(|s| s == "orb");
    if !(icon_is_orb_token || mask_is_orb_token || icon_is_default_orb) {
        return None;
    }
    icon_raw
        .and_then(orb::parse_orb_shape)
        .or_else(|| mask_raw.and_then(orb::parse_orb_shape))
        .or_else(|| Some((orb::default_avatar_index_for(profile), false)))
}

pub(crate) fn hsla_to_rgb_u8(color: Hsla) -> (u8, u8, u8) {
    let rgba = Rgba::from(color);
    let to_u8 = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
    (to_u8(rgba.r), to_u8(rgba.g), to_u8(rgba.b))
}

pub(crate) fn resolve_avatar_parts(
    profile: &str,
    spec: Option<&AgentAvatarSpec>,
) -> (AvatarContentKind, Option<ImageSource>, Option<String>, Icon) {
    let Some(entry) = spec else {
        // Non-empty profiles without an explicit appearance spec render their hashed `AgentOrb`
        // (`519585b:simplified-bot-chat-row.tsx:150`). Empty/whitespace profiles with no spec keep
        // `DefaultRobot` for legacy unconfigured-slot callers (`state_tests.rs`).
        let kind = if profile.trim().is_empty() {
            AvatarContentKind::DefaultRobot
        } else {
            AvatarContentKind::Orb {
                index: orb::default_avatar_index_for(profile),
                inverted: false,
            }
        };
        return (kind, None, None, Icon::AgentRobot);
    };
    let image = entry.image_url.as_deref().and_then(parse_avatar_image);
    let emoji = trimmed_emoji(spec);
    let glyph = resolve_avatar_icon(spec);
    let has_icon_name = entry
        .icon_name
        .as_deref()
        .is_some_and(|n| !n.trim().is_empty());
    let kind = if image.is_some() {
        AvatarContentKind::Image
    } else if let Some(ref text) = emoji {
        AvatarContentKind::Emoji(text.clone())
    } else if let Some((index, inverted)) = resolve_orb_spec(profile, entry) {
        AvatarContentKind::Orb { index, inverted }
    } else if has_icon_name {
        AvatarContentKind::Icon(glyph)
    } else {
        AvatarContentKind::DefaultRobot
    };
    (kind, image, emoji, glyph)
}

#[cfg(test)]
pub(crate) fn classify_avatar_content(spec: Option<&AgentAvatarSpec>) -> AvatarContentKind {
    resolve_avatar_parts("", spec).0
}

#[cfg(test)]
pub(crate) fn classify_avatar_content_for(
    profile: &str,
    spec: Option<&AgentAvatarSpec>,
) -> AvatarContentKind {
    resolve_avatar_parts(profile, spec).0
}

fn render_fallback_glyph(emoji: Option<&str>, glyph: Icon, fg: Hsla) -> AnyElement {
    if let Some(text) = emoji {
        div()
            .flex_none()
            .text_size(px(AGENT_TILE_EMOJI_PX))
            .line_height(relative(1.0))
            .text_color(fg)
            .child(SharedString::from(text.to_owned()))
            .into_any_element()
    } else {
        icon(glyph, AGENT_TILE_ICON_PX, fg).into_any_element()
    }
}

/// Renders the 32x32px circular agent avatar tile inside an agent card.
pub(crate) fn render_agent_avatar_tile(
    agent: &AgentCardModel,
    spec: Option<&AgentAvatarSpec>,
    theme: &Theme,
) -> Div {
    let (mut bg, fg, mut border) = avatar_tile_colors(agent, spec, theme);
    let (kind, image, emoji, glyph) = resolve_avatar_parts(&agent.profile, spec);
    let mode_tag = kind.mode_tag();

    let content = if let Some(source) = image {
        let loading_emoji = emoji.clone();
        let fallback_emoji = emoji;
        let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
        // Mirror `.portal-agent-orb::after` (`agent-orb.css:42-49`): paint the 1px inset rim
        // directly on the full-bleed photo so GPUI's parent layout border never shrinks it.
        border = None;
        let avatar_id = SharedString::from(format!("portal-agent-avatar-img-{}", agent.profile));
        img(source)
            .size_full()
            .rounded(px(radius::PORTAL_SIDEBAR_AGENT_AVATAR_RADIUS))
            .object_fit(ObjectFit::Cover)
            .border_1()
            .border_color(ring)
            .with_loading(move || render_fallback_glyph(loading_emoji.as_deref(), glyph, fg))
            .with_fallback(move || render_fallback_glyph(fallback_emoji.as_deref(), glyph, fg))
            .id(avatar_id)
            .into_any_element()
    } else if let AvatarContentKind::Orb { index, inverted } = kind {
        let mask = resolve_orb_mask(&agent.profile, spec);
        let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
        let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
        bg = mask_color;
        if let Some(rendered) = orb::render_orb_image(index, inverted, hsla_to_rgb_u8(mask_color)) {
            // Paint the 1px inset hairline rim directly on the full-bleed orb image so
            // GPUI's parent layout border does not shrink the 32x32 artwork circle.
            border = None;
            let orb_id = SharedString::from(format!("portal-agent-orb-img-{}", agent.profile));
            img(ImageSource::Render(rendered))
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .border_1()
                .border_color(ring)
                .id(orb_id)
                .into_any_element()
        } else {
            border = Some(ring);
            render_fallback_glyph(None, Icon::AgentRobot, contrast_ink_for(mask_color, theme))
        }
    } else {
        let (fb_emoji, fb_glyph) = kind.fallback_parts();
        render_fallback_glyph(fb_emoji, fb_glyph, fg)
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(spacing::PORTAL_SIDEBAR_AGENT_AVATAR))
        .rounded(px(radius::PORTAL_SIDEBAR_AGENT_AVATAR_RADIUS))
        .overflow_hidden()
        .bg(bg)
        .when_some(border, |el, color| el.border_1().border_color(color))
        .debug_selector(move || format!("portal-agent-avatar-{mode_tag}"))
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Image;
    use std::sync::Arc;

    fn agent(profile: &str, selected: bool, is_bot: bool) -> AgentCardModel {
        AgentCardModel {
            profile: profile.into(),
            display_name: profile.into(),
            selected,
            is_bot,
            ..AgentCardModel::default()
        }
    }

    #[test]
    fn bot_and_primary_agent_tiles_render_hashed_green_orb_without_brand_blue() {
        let bot = agent("bot-agent", true, true);
        let primary = agent("primary-agent", true, false);
        let default_agent = agent("default", true, false);
        let empty_spec = AgentAvatarSpec::default();
        let photo_spec = AgentAvatarSpec {
            image_url: Some("data:image/png;base64,iVBORw==".into()),
            mask_id: Some("red".into()),
            ..AgentAvatarSpec::default()
        };
        let red_spec = AgentAvatarSpec {
            color_key: Some("red".into()),
            ..AgentAvatarSpec::default()
        };

        for theme in [Theme::dark(), Theme::light()] {
            let green = theme.token_color("portal-orb-mask-green", colors::PORTAL_ORB_MASK_GREEN);
            let blue = theme.token_color("portal-orb-mask-blue", colors::PORTAL_ORB_MASK_BLUE);
            let red = theme.token_color("portal-orb-mask-red", colors::PORTAL_ORB_MASK_RED);
            assert_ne!(green, theme.brand());

            for spec in [None, Some(&empty_spec)] {
                let mut bot_tile = render_agent_avatar_tile(&bot, spec, &theme);
                assert_eq!(bot_tile.style().background, Some(green.into()));
                assert_ne!(bot_tile.style().background, Some(theme.brand().into()));
                // Outer frame stays borderless so the 1px inset ring sits on the full-bleed image.
                assert_eq!(bot_tile.style().border_widths.top, None);
                let _ = bot_tile.into_any_element();
            }

            let mut primary_tile = render_agent_avatar_tile(&primary, None, &theme);
            assert_eq!(primary_tile.style().background, Some(green.into()));
            assert_eq!(primary_tile.style().border_widths.top, None);
            let _ = primary_tile.into_any_element();

            let mut default_tile = render_agent_avatar_tile(&default_agent, None, &theme);
            assert_eq!(default_tile.style().background, Some(blue.into()));
            assert_eq!(default_tile.style().border_widths.top, None);
            let _ = default_tile.into_any_element();

            let mut red_tile = render_agent_avatar_tile(&bot, Some(&red_spec), &theme);
            assert_eq!(red_tile.style().background, Some(red.into()));
            assert_eq!(red_tile.style().border_widths.top, None);
            let _ = red_tile.into_any_element();

            // Custom raster photo takes precedence and keeps the 1px inset ring on `img(...)`.
            assert_eq!(
                classify_avatar_content_for("bot-agent", Some(&photo_spec)),
                AvatarContentKind::Image
            );
            let mut photo_tile = render_agent_avatar_tile(&bot, Some(&photo_spec), &theme);
            assert_eq!(photo_tile.style().border_widths.top, None);
            let _ = photo_tile.into_any_element();

            // Verify `lighten` tint floors for `bot-agent` (index 66) in both dark and light modes.
            let mask_rgb = hsla_to_rgb_u8(green);
            let expected_rgb = if theme.is_dark() {
                (0, 242, 121)
            } else {
                (0, 122, 61)
            };
            assert_eq!(mask_rgb, expected_rgb);
            let frame = orb::render_orb_image(66, false, mask_rgb).expect("render bot-agent orb");
            let bgra = frame.as_bytes(0).expect("BGRA frame bytes");
            assert_eq!(bgra.len(), 64 * 64 * 4);
            for px_bytes in bgra.as_chunks::<4>().0 {
                assert!(px_bytes[2] >= mask_rgb.0);
                assert!(px_bytes[1] >= mask_rgb.1);
                assert!(px_bytes[0] >= mask_rgb.2);
                assert_eq!(px_bytes[3], 255);
            }
        }
    }

    #[test]
    fn parse_avatar_image_caches_hits_bounds_fifo_and_rejects_animated_bombs() {
        let url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
        assert!(matches!(
            (parse_avatar_image(url), parse_avatar_image(&format!(" {url} "))),
            (Some(ImageSource::Image(a)), Some(ImageSource::Image(b))) if Arc::ptr_eq(&a, &b)
        ));
        let (mut cache, mut calls) = (AvatarImageCache::default(), 0usize);
        for i in 0..=(MAX_AVATAR_IMAGE_CACHE_ENTRIES + 2) {
            let key = avatar_image_cache_key(&format!("data:image/png;base64,{i:04}"));
            let _ = cache.get_or_insert_with(key, || {
                calls += 1;
                Some(CachedAvatarImage::Image(
                    Image::from_bytes(ImageFormat::Png, vec![i as u8]).into(),
                ))
            });
            let _ = cache.get_or_insert_with(key, || {
                calls += 1;
                None
            });
        }
        assert_eq!(calls, MAX_AVATAR_IMAGE_CACHE_ENTRIES + 3);
        assert_eq!(cache.entries.len(), MAX_AVATAR_IMAGE_CACHE_ENTRIES);
        let gif_1 = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=";
        let gif_2 = "R0lGODlhABAAEAAAACwAAAAAAQABAAACAkQBACwAAAAAAQABAAACAkQBADs=";
        let webp_a = "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAACAAAA/w8A/w8A";
        assert!(parse_avatar_image(gif_1).is_some());
        assert!(decode_avatar_data_image(ImageFormat::Gif, RasterFormat::Gif, gif_2).is_none());
        assert!(parse_avatar_image(webp_a).is_none());
    }
}
