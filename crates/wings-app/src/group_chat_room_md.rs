//! Markdown rendering and member-avatar helpers for canonical group chat rooms.
//!
//! Reuses `wings_transcript::markdown::{parse_room_message, render_blocks}` for safe
//! transcript markdown rendering, routes link clicks through
//! `crate::workspace_actions::browser_pane::open_link`, and resolves circular
//! member avatars from `cached_appearances` / `cached_avatar_assets` / sidebar
//! `agent_avatars` using only Wings design tokens.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, OnceLock};
use wings_ui::scale::px;

use gpui::{
    App, AssetSource, Context, Div, ElementId, Hsla, Image, ImageFormat, ImageSource,
    InteractiveElement, ObjectFit, ParentElement, RenderImage, Result, Rgba, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, SvgRenderer, Window, div, img,
};
use wings_overview::group::default_orb;
use wings_protocol::groups::CanonicalRoomMember;
use wings_sidebar::model::AgentAvatarSpec;
use wings_tokens::generated::{ColorPair, colors};
use wings_transcript::markdown::{Block, parse_room_message};
use wings_transcript::model::{TranscriptAction, TranscriptState};
use wings_transcript::{ChipBoundsMap, render_blocks_with_bounds};
use wings_ui::image_memory::{PHOTO_PX, shrink};
use wings_ui::{Theme, raster_guard as rg};

use crate::live_project::live_project_glue::overview_avatar_glue as avatar_dims;
use crate::live_rest::ProfileAppearance;
use crate::upstream::bridge_ops::themes::parse_data_image_url;
use crate::workspace::WingsWorkspace;
use crate::workspace_actions::browser_pane;

/// Column width shared by message avatars and notice-row alignment (`w-7` / `28px`).
pub(super) const ROOM_AVATAR_SIZE: f32 = 28.0;
/// Compact avatar size shown beside member-scoped notice rows (`16px`).
pub(super) const NOTICE_AVATAR_SIZE: f32 = 16.0;
/// Horizontal gap between the avatar column and message body (`gap-3` / `12px`).
pub(in super::super) const AVATAR_GAP_PX: f32 = 12.0;

const WIDE_TABLE_MIN_COLS: usize = 5;
const WIDE_TABLE_COL_MIN_W: f32 = 136.0;
const SEGMENT_GAP_PX: f32 = 12.0;

const ORB_GRID: usize = 16;
const ORB_TILE_PX: usize = 64;
const ORB_ATLAS_PX: usize = wings_ui::agent_sheet::SHEET_PX;
const MAX_ORB_CACHE_ENTRIES: usize = 64;
const MAX_PHOTO_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_PHOTO_BASE64_BYTES: usize = MAX_PHOTO_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_PHOTO_DATA_URL_HEADER_BYTES: usize = 32;
const MAX_PHOTO_CACHE_ENTRIES: usize = 32;
const PROFILE_HASH_MULTIPLIER: u32 = 31;
const WCAG_DARK_INK_THRESHOLD: f32 = 0.179;

/// Parsed room-avatar sources borrowed from [`WingsWorkspace`].
#[derive(Clone, Copy)]
pub(crate) struct AvatarSources<'a> {
    pub(crate) appearances: &'a HashMap<String, ProfileAppearance>,
    pub(crate) avatar_assets: &'a HashMap<String, Option<String>>,
    pub(crate) agent_avatars: &'a HashMap<String, AgentAvatarSpec>,
}

/// Returns `--portal-conversation-fill` (`PORTAL_RAW_INK_5` dark, `PORTAL_RAW_INK_2` light),
/// matching `wings-transcript/src/hover.rs` and `thread/redesign.css:23,64`.
pub(in super::super) fn conversation_fill(theme: &Theme) -> Hsla {
    if theme.is_dark() {
        theme.token_color("portal-raw-ink-5", colors::PORTAL_RAW_INK_5)
    } else {
        theme.token_color("portal-raw-ink-2", colors::PORTAL_RAW_INK_2)
    }
}

/// Parses a group-chat message body into structured Markdown [`Block`] nodes.
pub(crate) fn parse_message_blocks(body: &str) -> Vec<Block> {
    parse_room_message(body)
}

fn dispatch_room_action(
    ws: &mut WingsWorkspace,
    action: TranscriptAction,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    match action {
        TranscriptAction::OpenUrl(url) => browser_pane::open_link(ws, &url, Some(window), cx),
        TranscriptAction::CopySelection(text) => {
            if !text.is_empty() {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
        }
        TranscriptAction::FocusTranscript => {
            if let Some(active) = ws.group_chats.active_room.as_ref() {
                active
                    .selection
                    .set_scroll_handle(Some(active.scroll.handle().clone()));
                active
                    .history
                    .update(cx, super::super::history::RoomPart::invalidate);
            }
            ws.workspace.composer.focused = false;
            ws.workspace.sidebar.search_focused = false;
            ws.restore_root_focus(Some(window), cx);
            cx.notify();
        }
        TranscriptAction::CopyCode(_)
        | TranscriptAction::ToggleCodeBlock(_)
        | TranscriptAction::OpenUrlInApp(_)
        | TranscriptAction::OpenUrlExternal(_)
        | TranscriptAction::CopyResolvedUrl(_)
        | TranscriptAction::SaveImage(..)
        | TranscriptAction::OpenImageMenu(..) => ws.handle_transcript_action_in(action, window, cx),
        // Ignore transcript-only actions (e.g. hover cards whose bounds are not tracked here).
        _ => {}
    }
}

pub(in super::super) fn make_action_callback(
    cx: &Context<WingsWorkspace>,
) -> impl Fn(TranscriptAction, &mut Window, &mut App) + 'static {
    let weak = cx.entity().downgrade();
    move |action, window, cx| {
        let _ = weak.update(cx, |ws, cx| dispatch_room_action(ws, action, window, cx));
    }
}

fn is_wide_table(block: &Block) -> bool {
    matches!(block, Block::Table { headers, .. } if headers.len() >= WIDE_TABLE_MIN_COLS)
}

/// Renders parsed Markdown [`Block`] nodes via `wings_transcript::markdown::render_blocks`.
///
/// Wraps wide tables (`>= 5` columns) in a horizontally scrollable container with
/// `restrict_scroll_to_axis()` so columns remain readable inside the centered column.
pub(super) fn render_markdown_body(
    blocks: &[Block],
    id_prefix: &str,
    state: &TranscriptState,
    theme: &Theme,
    bounds_sink: Option<&ChipBoundsMap>,
    cx: &Context<WingsWorkspace>,
) -> Div {
    let draw = |slice: &[Block], sid: &str| {
        render_blocks_with_bounds(
            slice,
            sid,
            state,
            theme,
            bounds_sink,
            make_action_callback(cx),
        )
    };
    if !blocks.iter().any(is_wide_table) {
        return draw(blocks, id_prefix);
    }
    let mut out = div().flex().flex_col().w_full().min_w_0();
    let (mut start, mut seg, mut has_prev) = (0usize, 0usize, false);
    for (idx, block) in blocks.iter().enumerate() {
        let Block::Table { headers, .. } = block else {
            continue;
        };
        if headers.len() < WIDE_TABLE_MIN_COLS {
            continue;
        }
        if start < idx {
            let sid = format!("{id_prefix}-s{seg}");
            let mut part = draw(&blocks[start..idx], &sid);
            if has_prev {
                part = part.mt(px(SEGMENT_GAP_PX));
            }
            out = out.child(part);
            seg += 1;
            has_prev = true;
        }
        let sid = format!("{id_prefix}-t{seg}");
        let min_w = (headers.len() as f32) * WIDE_TABLE_COL_MIN_W;
        let tbl = draw(&blocks[idx..=idx], &sid);
        let mut scroller = div()
            .id(ElementId::Name(SharedString::from(format!("{sid}-scroll"))))
            .flex()
            .items_start()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(div().flex_none().min_w(px(min_w)).child(tbl));
        if has_prev {
            scroller = scroller.mt(px(SEGMENT_GAP_PX));
        }
        out = out.child(scroller);
        seg += 1;
        start = idx + 1;
        has_prev = true;
    }
    if start < blocks.len() {
        let sid = format!("{id_prefix}-s{seg}");
        let mut part = draw(&blocks[start..], &sid);
        if has_prev {
            part = part.mt(px(SEGMENT_GAP_PX));
        }
        out = out.child(part);
    }
    out
}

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
    const ALL: [Self; 8] = [
        Self::Blue,
        Self::Violet,
        Self::Pink,
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Cyan,
    ];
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

fn ne(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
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

struct BoundedCache<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for BoundedCache<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> BoundedCache<K, V> {
    fn get_or_insert_with(&mut self, key: K, max: usize, build: impl FnOnce() -> V) -> V {
        if let Some(hit) = self.entries.get(&key) {
            return hit.clone();
        }
        let val = build();
        if self.entries.len() >= max
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key.clone(), val.clone());
        self.order.push_back(key);
        val
    }
}

type OrbCacheKey = (u8, bool, u8, u8, u8);
type PhotoCacheKey = (usize, u64, u64);

fn render_orb_tile(index: u8, inverted: bool, rgb: (u8, u8, u8)) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<BoundedCache<OrbCacheKey, Arc<RenderImage>>>> = OnceLock::new();
    let key: OrbCacheKey = (index, inverted, rgb.0, rgb.1, rgb.2);
    let mutex = CACHE.get_or_init(|| Mutex::new(BoundedCache::default()));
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
    Some(guard.get_or_insert_with(key, MAX_ORB_CACHE_ENTRIES, || built))
}

fn photo_cache_key(trimmed: &str) -> PhotoCacheKey {
    static HASHERS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    let (h0, h1) = HASHERS.get_or_init(|| (RandomState::new(), RandomState::new()));
    let bytes = trimmed.as_bytes();
    (bytes.len(), h0.hash_one(bytes), h1.hash_one(bytes))
}

fn parse_photo_data_url_header(raw: &str) -> Option<&str> {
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

fn decode_photo_data_url(trimmed: &str) -> Option<Arc<RenderImage>> {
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

fn resolve_room_photo(raw: &str) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<BoundedCache<PhotoCacheKey, Option<Arc<RenderImage>>>>> =
        OnceLock::new();
    let trimmed = parse_photo_data_url_header(raw)?;
    let key = photo_cache_key(trimmed);
    let mutex = CACHE.get_or_init(|| Mutex::new(BoundedCache::default()));
    if let Some(hit) = mutex
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .get(&key)
    {
        return hit.clone();
    }
    let decoded = decode_photo_data_url(trimmed);
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(key, MAX_PHOTO_CACHE_ENTRIES, || decoded)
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

/// Computes up to two uppercase alphanumeric initials from a speaker label.
pub(crate) fn initials_for(label: &str) -> String {
    let mut out = String::new();
    for part in label.split(|c: char| !c.is_alphanumeric()) {
        if let Some(ch) = part.chars().next() {
            for up in ch.to_uppercase() {
                out.push(up);
            }
            if out.chars().count() >= 2 {
                break;
            }
        }
    }
    if out.is_empty() { "?".to_owned() } else { out }
}

fn is_peer_member(member: &CanonicalRoomMember) -> bool {
    member
        .target
        .as_ref()
        .and_then(|t| t.get("kind"))
        .and_then(|v| v.as_str())
        .is_some_and(|k| k == "peer")
}

fn local_lookup_keys<'a>(
    member: Option<&'a CanonicalRoomMember>,
    member_id: Option<&'a str>,
) -> Vec<&'a str> {
    let mut keys = Vec::new();
    if let Some(m) = member {
        if is_peer_member(m) {
            return keys;
        }
        if let Some(tp) = m
            .target
            .as_ref()
            .and_then(|t| t.get("profile"))
            .and_then(|v| v.as_str())
            .and_then(ne)
        {
            keys.push(tp);
        }
        if let Some(p) = ne(&m.profile) {
            keys.push(p);
        }
        if let Some(h) = ne(&m.handle) {
            keys.push(h);
        }
    }
    if let Some(id) = member_id.and_then(ne) {
        keys.push(id);
    }
    keys
}

/// Renders a circular member avatar using cached photo, orb shape/tint, or tinted initials.
pub(super) fn render_member_avatar(
    id_key: &str,
    member: Option<&CanonicalRoomMember>,
    member_id: Option<&str>,
    label: &str,
    size: f32,
    sources: AvatarSources<'_>,
    theme: &Theme,
) -> Div {
    let keys = local_lookup_keys(member, member_id);
    let app = keys.iter().find_map(|k| sources.appearances.get(*k));
    let asset = keys
        .iter()
        .find_map(|k| sources.avatar_assets.get(*k).and_then(|v| v.as_deref()))
        .and_then(ne);
    let spec = keys.iter().find_map(|k| sources.agent_avatars.get(*k));
    let shape_only = app
        .and_then(|a| a.image_kind.as_deref())
        .and_then(ne)
        .is_some_and(|v| v.eq_ignore_ascii_case("shape"));
    let photo_url = if shape_only {
        None
    } else {
        asset
            .or_else(|| app.and_then(|a| a.image.as_deref()).and_then(ne))
            .or_else(|| spec.and_then(|s| s.image_url.as_deref()).and_then(ne))
    };
    let shape = app
        .and_then(|a| a.shape.as_deref())
        .and_then(parse_orb_shape)
        .or_else(|| {
            spec.and_then(|s| s.icon_name.as_deref())
                .and_then(parse_orb_shape)
        })
        .or_else(|| {
            spec.and_then(|s| s.mask_id.as_deref())
                .and_then(parse_orb_shape)
        });
    let seed = member
        .and_then(|m| ne(&m.profile).or_else(|| ne(&m.handle)))
        .or(member_id.and_then(ne))
        .unwrap_or(label);
    // Everyone has a face: letters are for a name without a member.
    let shape = shape.or_else(|| member.map(|_| (default_orb(seed), false)));
    let mask = spec
        .and_then(|s| s.mask_id.as_deref())
        .and_then(PortalOrbMask::from_id)
        .or_else(|| {
            app.and_then(|a| a.color.as_deref())
                .and_then(PortalOrbMask::from_color_str)
        })
        .or_else(|| {
            spec.and_then(|s| s.color_key.as_deref())
                .and_then(PortalOrbMask::from_color_str)
        })
        .unwrap_or_else(|| profile_hue(seed).map_or(PortalOrbMask::Blue, PortalOrbMask::from_hue));
    let mask_color = theme.token_color(mask.token_name(), mask.color_pair());
    let ring = theme.token_color("portal-orb-ring", colors::PORTAL_ORB_RING);
    let frame = div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .overflow_hidden()
        .bg(mask_color)
        .debug_selector(|| "group-room-avatar".to_owned());
    let tile = |r, kind: &'static str| {
        img(ImageSource::Render(r))
            .size_full()
            .rounded_full()
            .object_fit(ObjectFit::Cover)
            .border_1()
            .border_color(ring)
            .id(SharedString::from(format!("{id_key}-avatar-{kind}")))
    };
    if let Some(photo) = photo_url.and_then(resolve_room_photo) {
        frame.child(tile(photo, "photo").debug_selector(|| "group-room-avatar-photo".to_owned()))
    } else if let Some((index, inverted)) = shape
        && let Some(rendered) = render_orb_tile(index, inverted, hsla_to_rgb_u8(mask_color))
    {
        frame.child(tile(rendered, "orb").debug_selector(|| "group-room-avatar-orb".to_owned()))
    } else {
        let ink = contrast_ink_for(mask_color, theme);
        let text_px = (size * 0.42).round().max(9.0);
        frame.border_1().border_color(ring).child(
            div()
                .debug_selector(|| "group-room-avatar-initials".to_owned())
                .text_size(px(text_px))
                .line_height(px(text_px))
                .font_weight(Theme::weight_semibold())
                .text_color(ink)
                .child(SharedString::from(initials_for(label))),
        )
    }
}
