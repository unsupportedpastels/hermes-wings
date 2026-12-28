//! Floating top-left `ChatIdentityChip` over the non-scrolling chat stage.
//!
//! Mirrors `28e866ada7` `apps/desktop/src/components/chat-identity-chip.{tsx,css}`
//! (rendered inside `[data-chat-surface]` at `apps/desktop/src/app/chat/index.tsx:707`),
//! `apps/desktop/src/lib/chat-agent-identity.ts`,
//! `apps/desktop/src/components/ui/agent-orb.{tsx,css}`, and
//! `apps/desktop/src/app/agent-settings/landing.ts`.
//!
//! Uses `anchored()` wrapped in [`z_order::deferred_layer`] on
//! [`z_order::STAGE_OVERLAY`] (`20`, below resize sashes and popovers) so the
//! chip floats above scrolled transcript rows with zero `.absolute()` calls and
//! costs the transcript zero layout height.
use super::WingsWorkspace;
use crate::live_project::live_project_glue::overview_avatar_glue as avatar_dims;
use crate::upstream::bridge_ops::themes::parse_data_image_url;
use crate::workspace_actions::browser_pane::view as browser_view;
use crate::{bootstrap::resolve_webapp_dir, globals::ProtocolClientGlobal};
use crate::{live_rest::percent_encode, secondary::SecondaryRouteRequest};
use gpui::{
    Anchor, AssetSource, Context, Deferred, Div, Hsla, Image, ImageFormat, ImageSource,
    InteractiveElement, MouseButton, ObjectFit, ParentElement, RenderImage, Result, Rgba,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, SvgRenderer, Window, anchored,
    div, img, point, prelude::FluentBuilder,
};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, OnceLock};
use wings_icons::generated::Icon;
use wings_shell::frame::MIN_CENTER_WIDTH;
use wings_shell::model::{NavDestination, ShellState, clamp_overview_width, clamp_sidebar_width};
use wings_sidebar::model::AgentAvatarSpec;
use wings_tokens::generated::{ColorPair, colors, font_size, radius, spacing};
use wings_transcript::view::{
    TRANSCRIPT_MAX_WIDTH, USER_BUBBLE_MIN_MAX_WIDTH, USER_BUBBLE_PADDING_X,
};
use wings_ui::image_memory::{PHOTO_PX, shrink};
use wings_ui::scale::{design, px};
use wings_ui::{Theme, icon::icon, raster_guard as rg, z_order};
pub(crate) const CHIP_HEIGHT_PX: f32 = 32.0; // chat-identity-chip.css:39
pub(crate) const CHIP_MAX_WIDTH_PX: f32 = 200.0; // chat-identity-chip.css:40
const CHIP_PAD_LEFT_PX: f32 = 7.0;
const CHIP_PAD_RIGHT_PX: f32 = 12.0;
pub(crate) const CHIP_ORB_SIZE_PX: f32 = 20.0;
const CHIP_ORB_FALLBACK_ICON_PX: f32 = 12.0;
const MIN_AGENT_COUNT: usize = 2;
const FRAME_HORIZONTAL_CHROME_PX: f32 = spacing::PORTAL_WORKSPACE_INSET_END + 2.0;
/// Minimum horizontal gap between the floating pill and the right-aligned user bubble.
pub(crate) const STAGE_PILL_GUTTER_GAP_PX: f32 = 16.0;
/// Top clearance (`12px` inset + `32px` chip = `44px`) reserved when the pill would collide.
pub(crate) const STAGE_PILL_CLEARANCE_PX: f32 = spacing::PORTAL_SPACE_COMPACT + CHIP_HEIGHT_PX;
const CHIP_CHROME_X_PX: f32 =
    2.0 + CHIP_PAD_LEFT_PX + CHIP_PAD_RIGHT_PX + CHIP_ORB_SIZE_PX + spacing::PORTAL_SPACE_TIGHT;
const USER_BUBBLE_CHROME_X_PX: f32 = 2.0 * (USER_BUBBLE_PADDING_X + 1.0);
const STAGE_PILL_BOUNDS_MAX_BYTES: usize = 256;
const STAGE_PILL_SCROLL_EPS_PX: f32 = 0.5;
const ORB_GRID: usize = 16;
const ORB_TILE_PX: usize = 64;
const ORB_ATLAS_PX: usize = wings_ui::agent_sheet::SHEET_PX;
const DEFAULT_AGENT_AVATAR_INDEX: u8 = 30;
const MAX_ORB_CACHE_ENTRIES: usize = 64;
pub(crate) const MAX_PHOTO_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PHOTO_BASE64_BYTES: usize = MAX_PHOTO_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_PHOTO_DATA_URL_HEADER_BYTES: usize = 32;
pub(crate) const MAX_PHOTO_CACHE_ENTRIES: usize = 32;
const FNV_OFFSET_BASIS: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;
const PROFILE_HASH_MULTIPLIER: u32 = 31;
const WCAG_DARK_INK_THRESHOLD: f32 = 0.179;
/// Resolved owning agent identity for the floating chat-stage chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StagePillIdentity {
    pub profile: String,
    pub title: String,
    pub connection_id: Option<String>,
}
/// The eight Portal orb color masks (`portal-profile-color.ts:19-100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PortalOrbMask {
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
    const ALL: [Self; 8] = {
        use PortalOrbMask::{Blue, Cyan, Green, Orange, Pink, Red, Violet, Yellow};
        [Blue, Violet, Pink, Red, Orange, Yellow, Green, Cyan]
    };
    const SPECS: [(&'static str, ColorPair, f32); 8] = {
        use colors as c;
        [
            ("portal-orb-mask-blue", c::PORTAL_ORB_MASK_BLUE, 240.0),
            ("portal-orb-mask-violet", c::PORTAL_ORB_MASK_VIOLET, 263.0),
            ("portal-orb-mask-pink", c::PORTAL_ORB_MASK_PINK, 337.0),
            ("portal-orb-mask-red", c::PORTAL_ORB_MASK_RED, 0.0),
            ("portal-orb-mask-orange", c::PORTAL_ORB_MASK_ORANGE, 23.0),
            ("portal-orb-mask-yellow", c::PORTAL_ORB_MASK_YELLOW, 60.0),
            ("portal-orb-mask-green", c::PORTAL_ORB_MASK_GREEN, 150.0),
            ("portal-orb-mask-cyan", c::PORTAL_ORB_MASK_CYAN, 180.0),
        ]
    };
    const fn token_name(self) -> &'static str {
        Self::SPECS[self as usize].0
    }
    const fn color_pair(self) -> ColorPair {
        Self::SPECS[self as usize].1
    }
    fn from_id(raw: &str) -> Option<Self> {
        let key = raw.trim();
        let idx = Self::SPECS.iter().position(|s| {
            key.eq_ignore_ascii_case(s.0.strip_prefix("portal-orb-mask-").unwrap_or(s.0))
        })?;
        Some(Self::ALL[idx])
    }
    fn from_hue(hue: f32) -> Self {
        let (mut best, mut best_dist) = (Self::Blue, f32::INFINITY);
        for (mask, (_, _, anchor)) in Self::ALL.into_iter().zip(Self::SPECS) {
            let diff = (anchor - hue).abs();
            let dist = diff.min(360.0 - diff);
            if dist < best_dist {
                (best_dist, best) = (dist, mask);
            }
        }
        best
    }
    fn from_color_str(raw: &str) -> Option<Self> {
        let t = raw.trim();
        let snap = || parse_color_hue(t).map_or(Self::Blue, Self::from_hue);
        (!t.is_empty()).then(|| Self::from_id(t).unwrap_or_else(snap))
    }
}
fn parse_color_hue(s: &str) -> Option<f32> {
    if let Some(rest) = ["hsl(", "hsla("].iter().find_map(|p| {
        s.get(..p.len())?
            .eq_ignore_ascii_case(p)
            .then(|| s[p.len()..].trim_start())
    }) {
        let end = rest
            .find(|c| !matches!(c, '0'..='9' | '.' | '-'))
            .unwrap_or(rest.len());
        let deg: f32 = rest[..end].parse().ok()?;
        return deg.is_finite().then(|| deg.rem_euclid(360.0));
    }
    let nib = |c: u8| char::from(c).to_digit(16).map(|d| d as f32);
    let pair = |hi, lo| Some(nib(hi)? * 16.0 + nib(lo)?);
    let (r, g, b) = match *s.strip_prefix('#')?.as_bytes() {
        [x, y, z] => (nib(x)? * 17.0, nib(y)? * 17.0, nib(z)? * 17.0),
        [r0, r1, g0, g1, b0, b1] => (pair(r0, r1)?, pair(g0, g1)?, pair(b0, b1)?),
        _ => return None,
    };
    let (rf, gf, bf) = (r / 255.0, g / 255.0, b / 255.0);
    let max = rf.max(gf).max(bf);
    let delta = max - rf.min(gf).min(bf);
    let sector = if delta == 0.0 {
        return None;
    } else if max == rf {
        ((gf - bf) / delta + 6.0).rem_euclid(6.0)
    } else if max == gf {
        (bf - rf) / delta + 2.0
    } else {
        (rf - gf) / delta + 4.0
    };
    Some(sector * 60.0)
}
type OrbCacheKey = (u8, bool, u8, u8, u8);
#[derive(Default)]
struct OrbCache {
    entries: HashMap<OrbCacheKey, Arc<RenderImage>>,
    order: VecDeque<OrbCacheKey>,
}
struct EmptyAssets;
impl AssetSource for EmptyAssets {
    fn load(&self, _: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }
    fn list(&self, _: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
fn empty_svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(EmptyAssets))
}
fn parse_orb_shape(raw: &str) -> Option<(u8, bool)> {
    let rest = raw.trim().strip_prefix("orb:")?;
    let (digits, inv) = rest
        .strip_suffix(":inv")
        .map_or((rest, false), |h| (h, true));
    let ok = !digits.is_empty() && digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| digits.parse::<u8>().ok())
        .flatten()
        .map(|n| (n, inv))
}
fn default_avatar_index_for(profile: &str) -> u8 {
    let key = profile.trim();
    if key.is_empty() || key == "default" || key == "hermes" {
        return DEFAULT_AGENT_AVATAR_INDEX;
    }
    let h = key.encode_utf16().fold(FNV_OFFSET_BASIS, |h, u| {
        (h ^ u32::from(u)).wrapping_mul(FNV_PRIME)
    });
    (h & 0xff) as u8
}
fn profile_hue(profile: &str) -> Option<f32> {
    let key = profile.trim();
    if key.is_empty() || key == "default" {
        return None;
    }
    let h = key.encode_utf16().fold(0_u32, |h, u| {
        h.wrapping_mul(PROFILE_HASH_MULTIPLIER)
            .wrapping_add(u32::from(u))
    });
    Some((h % 360) as f32)
}
fn resolve_orb_appearance(
    profile: &str,
    spec: Option<&AgentAvatarSpec>,
) -> (u8, bool, PortalOrbMask) {
    let icon = spec.and_then(|s| s.icon_name.as_deref());
    let mask_raw = spec.and_then(|s| s.mask_id.as_deref());
    let color = spec.and_then(|s| s.color_key.as_deref());
    let (index, inverted) = icon
        .and_then(parse_orb_shape)
        .or_else(|| mask_raw.and_then(parse_orb_shape))
        .unwrap_or_else(|| (default_avatar_index_for(profile), false));
    let mask = mask_raw
        .and_then(PortalOrbMask::from_id)
        .or_else(|| color.and_then(PortalOrbMask::from_color_str))
        .unwrap_or_else(|| {
            profile_hue(profile).map_or(PortalOrbMask::Blue, PortalOrbMask::from_hue)
        });
    (index, inverted, mask)
}

fn render_orb_image(index: u8, inverted: bool, rgb: (u8, u8, u8)) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<OrbCache>> = OnceLock::new();
    let key: OrbCacheKey = (index, inverted, rgb.0, rgb.1, rgb.2);
    let mutex = CACHE.get_or_init(|| Mutex::new(OrbCache::default()));
    if let Some(hit) = mutex
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .get(&key)
    {
        return Some(Arc::clone(hit));
    }
    let atlas = wings_ui::agent_sheet::gray()?;
    const HDR: &[u8] = b"P6\n64 64\n255\n";
    let (tx, ty) = (
        (usize::from(index) % ORB_GRID) * ORB_TILE_PX,
        (usize::from(index) / ORB_GRID) * ORB_TILE_PX,
    );
    let mut ppm = Vec::with_capacity(HDR.len() + ORB_TILE_PX * ORB_TILE_PX * 3);
    ppm.extend_from_slice(HDR);
    for dy in 0..ORB_TILE_PX {
        let row = (ty + dy) * ORB_ATLAS_PX + tx;
        for dx in 0..ORB_TILE_PX {
            let g = atlas[row + dx];
            let l = if inverted { 255 - g } else { g };
            ppm.extend_from_slice(&[l.max(rgb.0), l.max(rgb.1), l.max(rgb.2)]);
        }
    }
    let built = Image::from_bytes(ImageFormat::Pnm, ppm)
        .to_image_data(empty_svg_renderer())
        .ok()?;
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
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
fn hsla_to_rgb_u8(color: Hsla) -> (u8, u8, u8) {
    let r = Rgba::from(color);
    let u = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
    (u(r.r), u(r.g), u(r.b))
}
fn contrast_ink_for(bg: Hsla, theme: &Theme) -> Hsla {
    let lin = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = Rgba::from(bg);
    if 0.2126 * lin(r.r) + 0.7152 * lin(r.g) + 0.0722 * lin(r.b) > WCAG_DARK_INK_THRESHOLD {
        theme.token_color("portal-raw-black", colors::PORTAL_RAW_BLACK)
    } else {
        theme.token_color("portal-raw-pure-white", colors::PORTAL_RAW_PURE_WHITE)
    }
}
// `AgentAvatarSpec.image_url` is an owned `String` (rebuilt across sidebar syncs),
// so key by `(byte_len, siphash_0, siphash_1)` instead of `Weak<[u8]>`: avoids
// retaining raw base64 payloads, hits across rebuilds, and stays FIFO-bounded at 32.
pub(crate) type PhotoCacheKey = (usize, u64, u64);
#[derive(Default)]
pub(crate) struct AvatarPhotoCache {
    pub(crate) entries: HashMap<PhotoCacheKey, Option<Arc<RenderImage>>>,
    pub(crate) order: VecDeque<PhotoCacheKey>,
}
impl AvatarPhotoCache {
    fn insert(&mut self, key: PhotoCacheKey, image: Option<Arc<RenderImage>>) {
        let reusing = self.entries.contains_key(&key);
        if !reusing {
            while self.entries.len() >= MAX_PHOTO_CACHE_ENTRIES
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(key);
        }
        self.entries.insert(key, image);
    }
}
fn photo_cache() -> &'static Mutex<AvatarPhotoCache> {
    static CACHE: OnceLock<Mutex<AvatarPhotoCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(AvatarPhotoCache::default()))
}
pub(crate) fn photo_cache_key(trimmed: &str) -> PhotoCacheKey {
    static HASHERS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    let (h0, h1) = HASHERS.get_or_init(|| (RandomState::new(), RandomState::new()));
    let bytes = trimmed.as_bytes();
    (bytes.len(), h0.hash_one(bytes), h1.hash_one(bytes))
}
pub(crate) fn parse_photo_data_url_header(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let max_url = MAX_PHOTO_DATA_URL_HEADER_BYTES + 1 + MAX_PHOTO_BASE64_BYTES;
    if trimmed.is_empty() || trimmed.len() > max_url {
        return None;
    }
    let (hdr, payload) = trimmed.split_once(',')?;
    if hdr.len() > MAX_PHOTO_DATA_URL_HEADER_BYTES
        || payload.is_empty()
        || payload.len() > MAX_PHOTO_BASE64_BYTES
    {
        return None;
    }
    let mime_ok = [
        "data:image/png;base64",
        "data:image/jpeg;base64",
        "data:image/jpg;base64",
        "data:image/webp;base64",
        "data:image/gif;base64",
    ]
    .iter()
    .any(|m| hdr.eq_ignore_ascii_case(m));
    let pad = usize::from(payload.ends_with('=')) + usize::from(payload.ends_with("=="));
    let over = payload.len().is_multiple_of(4)
        && (payload.len() / 4) * 3 >= pad
        && (payload.len() / 4) * 3 - pad > MAX_PHOTO_IMAGE_BYTES;
    (mime_ok && !over).then_some(trimmed)
}
pub(crate) fn decode_photo_data_url(trimmed: &str) -> Option<Arc<RenderImage>> {
    let (ext, bytes) = parse_data_image_url(trimmed).ok()?;
    let (max_dim, max_b) = (
        avatar_dims::MAX_AVATAR_DIM,
        rg::MAX_STATIC_AVATAR_DECODED_BYTES,
    );
    let ok = avatar_dims::parse_raster_dimensions(ext, &bytes).is_some()
        && rg::check_static_or_bounded_raster(&bytes, max_dim, max_b, false);
    let format = match ext {
        "png" => ImageFormat::Png,
        "jpg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        _ => return None,
    };
    if bytes.is_empty() || bytes.len() > MAX_PHOTO_IMAGE_BYTES || !ok {
        return None;
    }
    let rendered = Image::from_bytes(format, bytes)
        .to_image_data(empty_svg_renderer())
        .ok()?;
    let size = (rendered.frame_count() == 1).then(|| rendered.size(0))?;
    let dim_ok = |n| u32::try_from(i32::from(n)).is_ok_and(|d| (1..=max_dim).contains(&d));
    (dim_ok(size.width) && dim_ok(size.height)).then(|| shrink(rendered, PHOTO_PX))
}
pub(crate) fn resolve_cached_photo(
    mutex: &Mutex<AvatarPhotoCache>,
    key: PhotoCacheKey,
    decode: impl FnOnce() -> Option<Arc<RenderImage>>,
) -> Option<Arc<RenderImage>> {
    if let Some(hit) = mutex
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .get(&key)
    {
        return hit.clone();
    }
    let decoded = decode();
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = guard.entries.get(&key) {
        return hit.clone();
    }
    guard.insert(key, decoded.clone());
    decoded
}
pub(crate) fn resolve_chip_photo(spec: Option<&AgentAvatarSpec>) -> Option<Arc<RenderImage>> {
    let trimmed = parse_photo_data_url_header(spec?.image_url.as_deref()?)?;
    resolve_cached_photo(photo_cache(), photo_cache_key(trimmed), || {
        decode_photo_data_url(trimmed)
    })
}
#[cfg(test)]
pub(crate) fn photo_cache_contains(raw: &str) -> bool {
    let Some(trimmed) = parse_photo_data_url_header(raw) else {
        return false;
    };
    let key = photo_cache_key(trimmed);
    photo_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .contains_key(&key)
}
fn ne(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}
type Ws = WingsWorkspace;
type Ctx<'a> = Context<'a, Ws>;
fn is_shape_image_kind(ws: &Ws, profile: &str, cx: &Ctx<'_>) -> bool {
    let cached = ws
        .live
        .cached_appearances
        .get(profile)
        .and_then(|a| a.image_kind.as_deref())
        .and_then(ne);
    let live = || {
        let g = cx.try_global::<ProtocolClientGlobal>()?;
        g.0.profile_appearance(profile)?
            .image_kind
            .as_deref()
            .and_then(ne)
    };
    cached
        .or_else(live)
        .is_some_and(|v| v.eq_ignore_ascii_case("shape"))
}
pub(crate) fn render_chip_orb(
    profile: &str,
    spec: Option<&AgentAvatarSpec>,
    allow: bool,
    theme: &Theme,
) -> Div {
    let (index, inverted, mask) = resolve_orb_appearance(profile, spec);
    let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
    let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
    let mut frame = div().flex_none().flex().items_center().justify_center();
    frame = frame.size(px(CHIP_ORB_SIZE_PX)).rounded_full();
    frame = frame.overflow_hidden().bg(mask_color);
    let frame = frame.debug_selector(|| "chat-agent-chip-avatar".to_owned());
    let tile = |r, kind: &'static str| {
        let id = SharedString::from(format!("chat-agent-chip-orb-{profile}-{kind}"));
        img(ImageSource::Render(r))
            .size_full()
            .rounded_full()
            .object_fit(ObjectFit::Cover)
            .border_1()
            .border_color(ring)
            .id(id)
    };
    if let Some(photo) = allow.then(|| resolve_chip_photo(spec)).flatten() {
        frame.child(
            tile(photo, "photo").debug_selector(|| "chat-agent-chip-avatar-photo".to_owned()),
        )
    } else if let Some(rendered) = render_orb_image(index, inverted, hsla_to_rgb_u8(mask_color)) {
        frame.child(tile(rendered, "orb"))
    } else {
        let ink = contrast_ink_for(mask_color, theme);
        let fallback = icon(Icon::AgentRobot, CHIP_ORB_FALLBACK_ICON_PX, ink);
        frame.border_1().border_color(ring).child(fallback)
    }
}
fn total_agent_count(ws: &Ws) -> usize {
    let sb = &ws.workspace.sidebar;
    let fleet: usize = sb.fleet_groups.iter().map(|g| g.agents.len()).sum();
    ws.workspace.agents.len().max(sb.agents.len()) + fleet
}
fn resolve_agent_title(ws: &Ws, p: &str) -> String {
    let w = &ws.workspace;
    let a = w.agent(p);
    let fa = a.and_then(|a| ne(&a.card.display_name).or_else(|| ne(&a.overview.display_name)));
    let sb = || {
        w.sidebar
            .agents
            .iter()
            .find(|c| c.profile == p)
            .and_then(|c| ne(&c.display_name))
    };
    let ov = || {
        (w.overview.agent.profile == p)
            .then(|| ne(&w.overview.agent.display_name))
            .flatten()
    };
    let fb = if p.eq_ignore_ascii_case("default") {
        "Hermes"
    } else {
        p
    };
    fa.or_else(sb).or_else(ov).unwrap_or(fb).to_owned()
}
/// Resolves the active chat's floating `ChatIdentityChip` identity when visible.
pub(crate) fn resolve_stage_pill(ws: &Ws) -> Option<StagePillIdentity> {
    let (w, sh) = (&ws.workspace, &ws.shell);
    let show = sh.active_nav.is_native()
        && sh.show_tab_bar
        && !ws.show_connect()
        && !w.transcript.messages.is_empty()
        && total_agent_count(ws) >= MIN_AGENT_COUNT;
    let sid = w
        .active_session_id
        .as_deref()
        .or_else(|| sh.active_tab().map(|t| t.id.as_str()));
    let p_sid = sid
        .and_then(|id| w.sessions.get(id))
        .and_then(|r| ne(&r.profile));
    let p_fb = ne(&w.active_profile).or_else(|| ne(&w.overview.agent.profile));
    let profile = show.then(|| p_sid.or(p_fb).unwrap_or("default").to_owned())?;
    let own = w.connection_id.trim();
    let ac = w
        .agent(&profile)
        .and_then(|a| a.overview.owner_connection_id.as_deref());
    let oc = w.overview.agent.owner_connection_id.as_deref();
    let connection_id = ac
        .or(oc)
        .and_then(ne)
        .filter(|c| *c != own)
        .map(str::to_owned);
    let title = resolve_agent_title(ws, &profile);
    Some(StagePillIdentity {
        profile,
        title,
        connection_id,
    })
}
/// Builds the Desktop `agentPageHref` route (`apps/desktop/src/app/agent-settings/landing.ts:52-59`).
pub(crate) fn agent_page_route(profile: &str, connection_id: Option<&str>) -> String {
    let mut route = format!("/settings?agentProfile={}", percent_encode(profile));
    if let Some(cid) = connection_id.and_then(ne) {
        route.push_str("&connection=");
        route.push_str(&percent_encode(cid));
    }
    route
}
fn open_agent_page(
    ws: &mut Ws,
    profile: &str,
    cid: Option<&str>,
    win: &mut Window,
    cx: &mut Ctx<'_>,
) {
    let route = agent_page_route(profile, cid);
    ws.shell.select_nav(NavDestination::Settings);
    ws.shell.show_tab_bar = false;
    ws.ensure_bridge_pump(win, cx);
    ws.sync_secondary_context();
    let dir = resolve_webapp_dir(ws.options.webapp_dir.as_deref());
    let req = SecondaryRouteRequest {
        destination: NavDestination::Settings,
        theme: ws.theme,
        profile,
        session_id: ws.workspace.active_session_id.as_deref(),
        webapp_dir: dir.as_deref(),
        gateway_display_url: ws.gateway_url.as_deref(),
    };
    let _ = ws.secondary.open_route_path(req, Some(&route), win, cx);
    cx.notify();
}
fn render_stage_pill(ws: &Ws, id: StagePillIdentity, t: &Theme, cx: &Ctx<'_>) -> Deferred {
    let spec = ws.workspace.sidebar.agent_avatars.get(&id.profile);
    let has_img = spec.is_some_and(|s| s.image_url.is_some());
    let allow = has_img && !is_shape_image_kind(ws, &id.profile, cx);
    let (hb, hbg) = (t.border_control(), t.elevated().blend(t.floating_hover()));
    let (weak, profile, cid) = (cx.weak_entity(), id.profile.clone(), id.connection_id);
    let weak_menu = cx.weak_entity();
    let (gap, top) = (spacing::PORTAL_SPACE_TIGHT, spacing::PORTAL_SPACE_COMPACT);
    let (rad, fs) = (
        radius::PORTAL_RADIUS_FLOATING,
        font_size::PORTAL_TYPE_COMPOSER_SIZE,
    );
    let mut c = div().id("portal-chat-agent-chip").flex().flex_row();
    c = c.items_center().debug_selector(|| "chat-agent-chip".into());
    c = c
        .gap(px(gap))
        .h(px(CHIP_HEIGHT_PX))
        .max_w(px(CHIP_MAX_WIDTH_PX));
    c = c
        .pl(px(CHIP_PAD_LEFT_PX))
        .pr(px(CHIP_PAD_RIGHT_PX))
        .border_1();
    c = c
        .border_color(t.border_hairline())
        .rounded(px(rad))
        .bg(t.elevated());
    c = c.shadow(t.shadow_floating()).text_color(t.text_primary());
    c = c
        .font_family(wings_ui::faces::body())
        .text_size(px(fs))
        .line_height(px(fs));
    c = c
        .font_weight(Theme::weight_semibold())
        .cursor_pointer()
        .occlude();
    c = c
        .hover(move |s| s.border_color(hb).bg(hbg))
        .on_click(move |_, w, cx| {
            let _ = weak.update(cx, |this, cx| {
                open_agent_page(this, &profile, cid.as_deref(), w, cx)
            });
        })
        .on_mouse_down(MouseButton::Right, move |_, _, cx| {
            cx.stop_propagation();
            let _ = weak_menu.update(cx, menu::open);
        });
    let lbl = div()
        .min_w_0()
        .truncate()
        .debug_selector(|| "chat-agent-chip-name".into());
    let c = c.child(render_chip_orb(&id.profile, spec, allow, t));
    let title = SharedString::from(id.title);
    let c = if menu::is_compact(cx) {
        let (tip, theme) = (title, *t);
        // The face alone; its name is the tooltip.
        c.w(px(CHIP_HEIGHT_PX))
            .px(px(0.0))
            .justify_center()
            .when(!ws.live.chip_menu, |el| {
                el.tooltip(move |_, cx| browser_view::tooltip(tip.clone(), theme, cx))
            })
    } else {
        c.child(lbl.child(title))
    };
    let ov = anchored()
        .anchor(Anchor::TopLeft)
        .snap_to_window()
        .offset(point(px(gap), px(top)))
        .child(c);
    z_order::deferred_layer(ov, z_order::STAGE_OVERLAY)
}
/// Estimates `portal-chat-stage` width for `viewport_w`, mirroring `wings_shell::frame`.
pub(crate) fn stage_width_for_viewport(viewport_w: f32, s: &ShellState) -> f32 {
    if !viewport_w.is_finite() || viewport_w <= 0.0 {
        return f32::INFINITY;
    }
    let avail = viewport_w - s.rail_width() - FRAME_HORIZONTAL_CHROME_PX;
    let pick = |on, f: fn(f32) -> f32, v| if on { f(v) } else { 0.0 };
    let sw = pick(s.sidebar_open, clamp_sidebar_width, s.sidebar_width);
    let ow = pick(s.overview_open, clamp_overview_width, s.overview_width);
    (avail - (sw + ow).min((avail - MIN_CENTER_WIDTH).max(0.0))).max(0.0)
}
fn stage_bubble_track(stage_w: f32) -> (f32, f32) {
    if !stage_w.is_finite() || stage_w <= 0.0 {
        return (0.0, 0.0);
    }
    let g = spacing::PORTAL_COLUMN_CONVERSATION_GUTTER;
    let inset = spacing::PORTAL_COMPOSER_INSET;
    let inner = (stage_w - 2.0 * g).max(0.0);
    let col = inner.min(TRANSCRIPT_MAX_WIDTH);
    let content = (col - 2.0 * inset).max(0.0);
    let bmax = content.min((content * 0.6).max(USER_BUBBLE_MIN_MAX_WIDTH));
    (g + (inner - col) * 0.5 + inset + content, bmax)
}
/// Leftmost x-offset reachable by a right-aligned user bubble inside `portal-chat-stage`.
pub(crate) fn stage_user_bubble_left_gutter(stage_w: f32) -> f32 {
    let (right, bmax) = stage_bubble_track(stage_w);
    right - bmax
}
/// Returns `true` when `w` cannot fit pill width `pw` beside bubble width `bw` with `16px` gap.
/// Missing, negative, or non-finite widths fall back to worst-case pill and bubble-track maxima.
pub(crate) fn stage_pill_needs_clearance_for_bounds(
    w: f32,
    pw: Option<f32>,
    bw: Option<f32>,
) -> bool {
    if !w.is_finite() || w < 0.0 {
        return false;
    }
    let (right, bmax) = stage_bubble_track(w);
    if bmax <= 0.0 {
        return true;
    }
    let cap = |v: Option<f32>, m: f32| {
        v.filter(|x| x.is_finite() && *x >= 0.0)
            .map_or(m, |x| x.min(m))
    };
    right - cap(bw, bmax)
        < spacing::PORTAL_SPACE_TIGHT + cap(pw, CHIP_MAX_WIDTH_PX) + STAGE_PILL_GUTTER_GAP_PX
}
/// Returns `true` when `stage_w` cannot fit the worst-case pill beside the user-bubble track.
pub(crate) fn stage_pill_needs_clearance(stage_w: f32) -> bool {
    let need = spacing::PORTAL_SPACE_TIGHT + CHIP_MAX_WIDTH_PX + STAGE_PILL_GUTTER_GAP_PX;
    stage_w.is_finite() && stage_w >= 0.0 && stage_user_bubble_left_gutter(stage_w) < need
}
#[path = "stage_pill_measure.rs"]
mod measure;
#[path = "stage_pill_menu.rs"]
pub(crate) mod menu;
pub(crate) use measure::stage_pill_offset_is_scrolled;
#[cfg(test)]
use measure::stage_pill_transcript_scrolled;
use measure::{measure_first_user_bubble_width, measure_stage_pill_width};
/// Attaches `ChatIdentityChip` to `portal-chat-stage`, reserving a clearance row when it would collide.
pub(crate) fn attach_stage_pill(
    ws: &Ws,
    mut stage: Div,
    bg: Hsla,
    t: &Theme,
    win: &Window,
    cx: &Ctx<'_>,
) -> Div {
    let tag = || "portal-chat-stage".to_owned();
    let Some(id) = resolve_stage_pill(ws) else {
        let _ = ws.transcript_follow.set_stage_pill_clear(false);
        return stage.debug_selector(tag);
    };
    let sw = stage_width_for_viewport(design(win.viewport_size().width), &ws.shell);
    let pill_width = || {
        if menu::is_compact(cx) {
            Some(CHIP_HEIGHT_PX)
        } else {
            measure_stage_pill_width(&id.title, win)
        }
    };
    // A leading reply, tool or disclosure starts at the reading column's left
    // edge, not the user-bubble track. Keep this independent of scroll and of
    // the growing reply's text so streaming cannot move the reader.
    let tr = &ws.workspace.transcript;
    let leading = tr.messages.first().is_some_and(|msg| {
        use wings_transcript::model::MessageRole;
        match msg.role {
            MessageRole::Assistant => true,
            MessageRole::System => {
                msg.notice_detail.as_deref().and_then(ne).is_some() || !msg.review_notes.is_empty()
            }
            MessageRole::User => false,
        }
    });
    let clear = if leading {
        let inset = if tr.prompt_ui.narrow {
            spacing::PORTAL_SPACE_COMPACT
        } else {
            spacing::PORTAL_COMPOSER_INSET
        };
        let cap = tr.reading_width.max_width_px().unwrap_or(sw);
        let left = ((sw - cap) * 0.5).max(spacing::PORTAL_COLUMN_CONVERSATION_GUTTER) + inset;
        let room = left - spacing::PORTAL_SPACE_TIGHT;
        room < CHIP_HEIGHT_PX
            || (room < CHIP_MAX_WIDTH_PX && room < pill_width().unwrap_or(CHIP_MAX_WIDTH_PX))
    } else {
        stage_pill_needs_clearance(sw)
            && stage_pill_needs_clearance_for_bounds(
                sw,
                pill_width(),
                measure_first_user_bubble_width(ws, win),
            )
    };
    if ws.transcript_follow.set_stage_pill_clear(clear)
        && super::workspace_scroll::can_auto_scroll(ws)
        && ws.transcript_follow.can_auto_follow()
    {
        ws.transcript_scroll.scroll_to_bottom();
    }
    let pill = render_stage_pill(ws, id, t, cx);
    let open = menu::render(ws, t, cx);
    if !clear {
        return stage
            .debug_selector(tag)
            .relative()
            .child(pill)
            .children(open);
    }
    stage.style().size.height = None;
    let row = div().flex_none().w_full().h(px(STAGE_PILL_CLEARANCE_PX));
    let mut outer = div().debug_selector(tag).relative().size_full().min_h_0();
    outer = outer.flex().flex_col().bg(bg);
    outer
        .child(row)
        .child(stage.flex_1())
        .child(pill)
        .children(open)
}
#[cfg(test)]
#[path = "stage_pill_tests.rs"]
mod tests;
