//! Maps the active sidebar [`wings_sidebar::model::AgentAvatarSpec`] and cached
//! `profiles.get_asset` raster `data:image/*;base64,` URLs into the Overview
//! `88x88` [`OverviewAvatar`] override with bounded decoded-byte caching.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use wings_overview::model::OverviewAvatar;
use wings_ui::raster_guard::{self, MAX_STATIC_AVATAR_DECODED_BYTES};

use super::{MAX_AVATAR_DATA_URL_BYTES, is_shape_kind, trim_owned};
use crate::fixture_loader::LoadedWorkspace;
use crate::live_client::LiveState;
use crate::upstream::bridge_ops::themes::parse_data_image_url;

/// Maximum decoded byte size accepted for a custom Overview avatar photo (2 MiB,
/// matching `wings-overview/src/orb.rs` and `wings-sidebar/src/avatar.rs`).
const MAX_AVATAR_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum natural width or height accepted for a custom avatar photo
/// (guards GPUI's downstream image decoders against huge decompression bombs).
pub(crate) const MAX_AVATAR_DIM: u32 = 4096;
/// Maximum number of decoded avatar entries retained in the process-wide cache.
const MAX_DECODED_AVATARS: usize = 32;
/// Maximum combined key + decoded-byte footprint retained in the cache (16 MiB).
const MAX_DECODED_CACHE_BYTES: usize = 16 * 1024 * 1024;

struct CachedAvatarPhoto {
    mime: &'static str,
    bytes: Arc<[u8]>,
}

type CachedAvatarValue = Option<CachedAvatarPhoto>;
type DecodedAvatar = (&'static str, Arc<[u8]>);

#[derive(Default)]
struct DecodedAvatarCache {
    entries: HashMap<Arc<str>, CachedAvatarValue>,
    order: VecDeque<Arc<str>>,
    total_bytes: usize,
}

impl DecodedAvatarCache {
    fn entry_weight(key: &str, value: &CachedAvatarValue) -> usize {
        key.len()
            .saturating_add(value.as_ref().map_or(0, |photo| photo.bytes.len()))
    }

    fn get(&self, key: &str) -> Option<Option<DecodedAvatar>> {
        self.entries.get(key).map(|value| {
            value
                .as_ref()
                .map(|photo| (photo.mime, Arc::clone(&photo.bytes)))
        })
    }

    fn insert_entry(&mut self, key: String, value: CachedAvatarValue) -> Option<DecodedAvatar> {
        if let Some(hit) = self.get(&key) {
            return hit;
        }
        let weight = Self::entry_weight(&key, &value);
        let result = value
            .as_ref()
            .map(|photo| (photo.mime, Arc::clone(&photo.bytes)));
        if weight > MAX_DECODED_CACHE_BYTES {
            return result;
        }
        while !self.order.is_empty()
            && (self.entries.len() >= MAX_DECODED_AVATARS
                || self.total_bytes.saturating_add(weight) > MAX_DECODED_CACHE_BYTES)
        {
            if let Some(oldest) = self.order.pop_front()
                && let Some(removed) = self.entries.remove(&oldest)
            {
                let dropped = Self::entry_weight(&oldest, &removed);
                self.total_bytes = self.total_bytes.saturating_sub(dropped);
            }
        }
        let shared_key: Arc<str> = Arc::from(key);
        self.entries.insert(Arc::clone(&shared_key), value);
        self.order.push_back(shared_key);
        self.total_bytes = self.total_bytes.saturating_add(weight);
        result
    }
}

fn shared_avatar_cache() -> &'static Mutex<DecodedAvatarCache> {
    static CACHE: OnceLock<Mutex<DecodedAvatarCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(DecodedAvatarCache::default()))
}

fn has_control_chars(raw: &str) -> bool {
    raw.bytes().any(|b| b < 0x20 || b == 0x7f) || raw.chars().any(char::is_control)
}

/// Matches the eight canonical Portal orb mask IDs in `wings-sidebar/src/avatar.rs`.
fn canonical_orb_mask(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "blue" => Some("blue"),
        "violet" => Some("violet"),
        "pink" => Some("pink"),
        "red" => Some("red"),
        "orange" => Some("orange"),
        "yellow" => Some("yellow"),
        "green" => Some("green"),
        "cyan" => Some("cyan"),
        _ => None,
    }
}

/// Parses a `BotMeta.shape` orb token (`^orb:(\d{1,3})(:inv)?$`, `0..=255`),
/// matching `wings-sidebar/src/orb.rs`.
fn parse_orb_shape(raw: &str) -> Option<u16> {
    let rest = raw.trim().strip_prefix("orb:")?;
    let digits = rest.strip_suffix(":inv").unwrap_or(rest);
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u8>().ok().map(u16::from)
}

pub(crate) fn parse_raster_dimensions(ext: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    raster_guard::parse_raster_dimensions_ext(ext, bytes)
}

pub(crate) fn avatar_dimensions_allowed(ext: &str, bytes: &[u8]) -> bool {
    parse_raster_dimensions(ext, bytes).is_some()
        && raster_guard::check_static_or_bounded_raster(
            bytes,
            MAX_AVATAR_DIM,
            MAX_STATIC_AVATAR_DECODED_BYTES,
            false,
        )
}

fn decode_raster_data_url(trimmed: &str) -> Option<(&'static str, Vec<u8>)> {
    let (_, payload) = trimmed.split_once(',')?;
    let bytes_in = payload.as_bytes();
    if bytes_in.is_empty() || !bytes_in.len().is_multiple_of(4) {
        return None;
    }
    let pad = usize::from(bytes_in.ends_with(b"=")) + usize::from(bytes_in.ends_with(b"=="));
    let decoded_len = (bytes_in.len() / 4) * 3 - pad;
    if decoded_len == 0 || decoded_len > MAX_AVATAR_IMAGE_BYTES {
        return None;
    }
    let (ext, bytes) = parse_data_image_url(trimmed).ok()?;
    if !avatar_dimensions_allowed(ext, &bytes) {
        return None;
    }
    let mime = match ext {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    };
    Some((mime, bytes))
}

fn decode_with_cache(
    cache: &Mutex<DecodedAvatarCache>,
    raw: &str,
    decode: impl FnOnce(&str) -> Option<(&'static str, Vec<u8>)>,
) -> Option<DecodedAvatar> {
    if has_control_chars(raw) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.len() > MAX_AVATAR_DATA_URL_BYTES
        || !trimmed
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(trimmed)
    {
        return hit;
    }
    let entry = decode(trimmed).and_then(|(mime, bytes)| {
        (!bytes.is_empty() && bytes.len() <= MAX_AVATAR_IMAGE_BYTES).then(|| CachedAvatarPhoto {
            mime,
            bytes: Arc::from(bytes),
        })
    });
    cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert_entry(trimmed.to_owned(), entry)
}

fn decode_cached_avatar_data_url(raw: &str) -> Option<(&'static str, Arc<[u8]>)> {
    decode_with_cache(shared_avatar_cache(), raw, decode_raster_data_url)
}

/// Builds the Overview `88x88` [`OverviewAvatar`] override for `profile` from
/// `ws.sidebar.agent_avatars` and `live.cached_appearances`.
///
/// Reuses cached decoded `Arc<[u8]>` raster payloads keyed by trimmed data URL
/// so repeated projection ticks avoid re-decoding base64 and preserve
/// `Arc::ptr_eq` identity for downstream `wings-overview` render-image caching.
/// Returns `None` when `profile` has no entry or only empty/default fields.
pub(crate) fn overview_avatar_for_profile(
    ws: &LoadedWorkspace,
    live: &LiveState,
    profile: &str,
) -> Option<OverviewAvatar> {
    let key = profile.trim();
    if key.is_empty() {
        return None;
    }
    let spec = ws.sidebar.agent_avatars.get(key)?;
    let color = spec
        .mask_id
        .as_deref()
        .and_then(canonical_orb_mask)
        .map(str::to_owned)
        .or_else(|| trim_owned(spec.color_key.as_deref()));
    let shape = spec
        .icon_name
        .as_deref()
        .and_then(parse_orb_shape)
        .or_else(|| spec.mask_id.as_deref().and_then(parse_orb_shape));
    let shape_only = is_shape_kind(
        live.cached_appearances
            .get(key)
            .and_then(|app| app.image_kind.as_deref()),
    );
    let photo = if shape_only {
        None
    } else {
        spec.image_url
            .as_deref()
            .and_then(decode_cached_avatar_data_url)
    };
    let (image_mime, image_bytes) = match photo {
        Some((mime, bytes)) => (Some(mime.to_owned()), Some(bytes)),
        None => (None, None),
    };
    if color.is_none() && shape.is_none() && image_bytes.is_none() {
        return None;
    }
    Some(OverviewAvatar {
        color,
        shape,
        image_mime,
        image_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;
    use wings_protocol::api::{Command, Connection, Event};
    use wings_protocol::core::Client;
    use wings_shell::model::ShellState;
    use wings_sidebar::model::AgentAvatarSpec;

    use crate::install_test_guards;
    use crate::live_project::live_project_glue::{record_avatar_asset, reset_offline_workspace};
    use crate::live_project::project_client;
    use crate::upstream::GatewayPortalUpstream;

    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
    const PNG_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
    const PNG_BYTES: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0,
        0, 1, 0, 0, 0, 1,
    ];

    fn empty_live() -> LiveState {
        LiveState::new(GatewayPortalUpstream::offline().shared_client())
    }

    #[test]
    fn overview_avatar_extracts_color_shape_and_returns_none_for_empty() {
        install_test_guards();
        let mut ws = LoadedWorkspace::empty(None);
        let live = empty_live();

        assert_eq!(overview_avatar_for_profile(&ws, &live, "ops"), None);
        assert_eq!(overview_avatar_for_profile(&ws, &live, "   "), None);

        ws.sidebar
            .agent_avatars
            .insert("empty".into(), AgentAvatarSpec::default());
        assert_eq!(overview_avatar_for_profile(&ws, &live, "empty"), None);

        ws.sidebar.agent_avatars.insert(
            "blank".into(),
            AgentAvatarSpec {
                icon_name: Some("terminal".into()),
                mask_id: Some("   ".into()),
                color_key: Some("  ".into()),
                image_url: Some("https://img.test/remote.png".into()),
                ..Default::default()
            },
        );
        assert_eq!(overview_avatar_for_profile(&ws, &live, "blank"), None);

        // Canonical `mask_id` beats `color_key`; `icon_name` orb token supplies shape.
        ws.sidebar.agent_avatars.insert(
            "masked".into(),
            AgentAvatarSpec {
                icon_name: Some(" orb:12:inv ".into()),
                mask_id: Some(" Violet ".into()),
                color_key: Some("red".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            overview_avatar_for_profile(&ws, &live, "masked"),
            Some(OverviewAvatar {
                color: Some("violet".into()),
                shape: Some(12),
                ..Default::default()
            })
        );

        // Shape-only `mask_id` does not override color (matches `wings-sidebar/src/avatar.rs`).
        ws.sidebar.agent_avatars.insert(
            "shape-only".into(),
            AgentAvatarSpec {
                mask_id: Some("orb:007".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            overview_avatar_for_profile(&ws, &live, "shape-only"),
            Some(OverviewAvatar {
                color: None,
                shape: Some(7),
                ..Default::default()
            })
        );

        // `mask_id` orb token + `color_key` hex/hsl + non-orb `icon_name`.
        ws.sidebar.agent_avatars.insert(
            "combo".into(),
            AgentAvatarSpec {
                icon_name: Some("terminal".into()),
                mask_id: Some("orb:255".into()),
                color_key: Some(" #ff1493 ".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            overview_avatar_for_profile(&ws, &live, "combo"),
            Some(OverviewAvatar {
                color: Some("#ff1493".into()),
                shape: Some(255),
                ..Default::default()
            })
        );

        // Invalid orb tokens yield `shape: None`.
        for bad in [
            "orb",
            "orb:",
            "orb:256",
            "orb:1000",
            "orb:-1",
            "orb:12:invert",
            "orb:12:inv:extra",
            "30",
        ] {
            assert_eq!(parse_orb_shape(bad), None, "{bad:?}");
        }
        assert_eq!(parse_orb_shape("orb:0"), Some(0));
    }

    #[test]
    fn overview_avatar_decodes_raster_reuses_arc_and_rejects_invalid_or_shape_kind() {
        install_test_guards();
        let mut ws = LoadedWorkspace::empty(None);
        let mut live = empty_live();

        const JPEG_BYTES: &[u8] = &[0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0];
        const WEBP_VP8L_BYTES: &[u8] = &[
            b'R', b'I', b'F', b'F', 17, 0, 0, 0, b'W', b'E', b'B', b'P', b'V', b'P', b'8', b'L', 5,
            0, 0, 0, 0x2f, 0, 0, 0, 0,
        ];
        const GIF_BYTES: &[u8] =
            b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
        for (url, mime, want) in [
            (PNG_URL, "image/png", PNG_BYTES),
            (
                "DATA:IMAGE/JPG;BASE64,/9j/wAALCAABAAEBAREA",
                "image/jpeg",
                JPEG_BYTES,
            ),
            (
                "data:image/jpeg;base64,/9j/wAALCAABAAEBAREA",
                "image/jpeg",
                JPEG_BYTES,
            ),
            (
                "data:image/webp;base64,UklGRhEAAABXRUJQVlA4TAUAAAAvAAAAAA==",
                "image/webp",
                WEBP_VP8L_BYTES,
            ),
            (
                "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAkQBADs=",
                "image/gif",
                GIF_BYTES,
            ),
        ] {
            ws.sidebar.agent_avatars.insert(
                "ops".into(),
                AgentAvatarSpec {
                    image_url: Some(url.into()),
                    ..Default::default()
                },
            );
            let got = overview_avatar_for_profile(&ws, &live, "ops").expect(url);
            assert_eq!(got.image_mime.as_deref(), Some(mime), "{url}");
            assert_eq!(got.image_bytes.as_deref(), Some(want), "{url}");
        }

        // `image_kind == "shape"` suppresses raster photo while preserving color/shape.
        ws.sidebar.agent_avatars.insert(
            "ops".into(),
            AgentAvatarSpec {
                color_key: Some("cyan".into()),
                icon_name: Some("orb:4".into()),
                image_url: Some(PNG_URL.into()),
                ..Default::default()
            },
        );
        live.cached_appearances.insert(
            "ops".into(),
            crate::live_client::ProfileAppearance {
                image_kind: Some("SHAPE".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            overview_avatar_for_profile(&ws, &live, "ops"),
            Some(OverviewAvatar {
                color: Some("cyan".into()),
                shape: Some(4),
                image_mime: None,
                image_bytes: None,
            })
        );
        live.cached_appearances.clear();

        // SVG, control chars, corrupt base64, headerless/oversized-dim, and > 2 MiB are rejected.
        // 2 MiB = 2_097_152 (% 3 == 2 -> 1 `=` pad); 2 MiB + 1 = 2_097_153 (% 3 == 0 -> no pad).
        let over_2mib_b64 = format!(
            "{PNG_B64}{}",
            "A".repeat((MAX_AVATAR_IMAGE_BYTES + 1 - 24).div_ceil(3) * 4)
        );
        let over_2mib_url = format!("data:image/png;base64,{over_2mib_b64}");
        let over_str_url = format!(
            "data:image/png;base64,{}",
            "A".repeat(MAX_AVATAR_DATA_URL_BYTES)
        );
        for bad in [
            "data:image/svg+xml;base64,PHN2Zz4=",
            "data:image/png;base64,AA\nAA",
            "data:image/png;base64,AAA",
            "data:image/png;base64,iVBORw0KGgo=",
            "data:image/jpeg;base64,SGVsbG8=",
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAAAAAAB",
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAEAAAAB",
            "data:image/jpeg;base64,/9j/wAALCBABAAEBAREA",
            "data:image/gif;base64,R0lGODlh/////w==",
            "data:image/webp;base64,UklGRhEAAABXRUJQVlA4TAUAAAAvABAAAA==",
            "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAAAAAAA/x8A/x8A",
            "data:image/gif;base64,R0lGODlhAQABAA==",
            "data:image/gif;base64,R0lGODlhABAAEAAAACwAAAAAAQABAAACAkQBACwAAAAAAQABAAACAkQBADs=",
            "data:image/webp;base64,UklGRhYAAABXRUJQVlA4WAoAAAACAAAA/w8A/w8A",
            over_2mib_url.as_str(),
            over_str_url.as_str(),
        ] {
            ws.sidebar.agent_avatars.insert(
                "bad".into(),
                AgentAvatarSpec {
                    image_url: Some(bad.into()),
                    ..Default::default()
                },
            );
            assert_eq!(
                overview_avatar_for_profile(&ws, &live, "bad"),
                None,
                "{bad}"
            );
        }

        // Exact 4096x4096 PNG, VP8 WebP, and exact 2 MiB decoded payload are accepted.
        for ok_url in [
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAEAAAABAA",
            "data:image/webp;base64,UklGRhYAAABXRUJQVlA4IAoAAAAAAACdASoBAAEA",
        ] {
            assert!(decode_raster_data_url(ok_url).is_some(), "{ok_url}");
        }
        let exact_2mib_b64 = format!(
            "{PNG_B64}{}=",
            "A".repeat((MAX_AVATAR_IMAGE_BYTES - 24).div_ceil(3) * 4 - 1)
        );
        let exact_2mib_url = format!("data:image/png;base64,{exact_2mib_b64}");
        ws.sidebar.agent_avatars.insert(
            "exact".into(),
            AgentAvatarSpec {
                image_url: Some(exact_2mib_url),
                ..Default::default()
            },
        );
        let exact = overview_avatar_for_profile(&ws, &live, "exact").expect("exact 2 MiB");
        assert_eq!(
            exact.image_bytes.as_deref().map(<[u8]>::len),
            Some(MAX_AVATAR_IMAGE_BYTES)
        );

        // Local cache verifies no redundant decode across hits (including whitespace-trimmed)
        // and shares a single `Arc<str>` key allocation between `entries` and `order`.
        let cache = Mutex::new(DecodedAvatarCache::default());
        let mut decode_calls = 0usize;
        let first = decode_with_cache(&cache, PNG_URL, |u| {
            decode_calls += 1;
            decode_raster_data_url(u)
        })
        .expect("first decode");
        let second = decode_with_cache(&cache, &format!(" {PNG_URL} "), |u| {
            decode_calls += 1;
            decode_raster_data_url(u)
        })
        .expect("cached decode");
        assert_eq!(decode_calls, 1);
        assert!(Arc::ptr_eq(&first.1, &second.1));
        {
            let guard = cache.lock().unwrap();
            let entry_key = guard.entries.keys().next().expect("entry key");
            let order_key = guard.order.front().expect("order key");
            assert!(Arc::ptr_eq(entry_key, order_key));
        }

        // Failed decodes (corrupt base64 or oversized decoded payload) are negative-cached.
        let corrupt = "data:image/png;base64,AAAA!!!!";
        for _ in 0..2 {
            assert_eq!(
                decode_with_cache(&cache, corrupt, |u| {
                    decode_calls += 1;
                    decode_raster_data_url(u)
                }),
                None
            );
        }
        assert_eq!(decode_calls, 2);
        for _ in 0..2 {
            assert_eq!(
                decode_with_cache(&cache, "data:image/png;base64,AA==", |_| {
                    decode_calls += 1;
                    Some(("image/png", vec![0u8; MAX_AVATAR_IMAGE_BYTES + 1]))
                }),
                None
            );
        }
        assert_eq!(decode_calls, 3);

        // FIFO entry cap bounds cache size to `MAX_DECODED_AVATARS`.
        for i in 0..=(MAX_DECODED_AVATARS + 2) {
            let mut guard = cache.lock().unwrap();
            guard.insert_entry(
                format!("k-{i}"),
                Some(CachedAvatarPhoto {
                    mime: "image/png",
                    bytes: Arc::from([i as u8]),
                }),
            );
        }
        assert_eq!(cache.lock().unwrap().entries.len(), MAX_DECODED_AVATARS);

        // Byte budget evicts oldest positive/negative entries strictly within `MAX_DECODED_CACHE_BYTES`.
        let mut sized = DecodedAvatarCache::default();
        let big_key = |i: usize| format!("k{i:02}{}", "a".repeat(2_000_000));
        for i in 0..6 {
            let val = (i % 2 == 0).then(|| CachedAvatarPhoto {
                mime: "image/png",
                bytes: Arc::from(vec![0u8; MAX_AVATAR_IMAGE_BYTES]),
            });
            sized.insert_entry(big_key(i), val);
            assert!(sized.total_bytes <= MAX_DECODED_CACHE_BYTES);
        }
        assert!(sized.entries.len() == sized.order.len() && sized.total_bytes > 0);
    }

    #[test]
    fn project_client_wires_avatar_reuses_arc_clears_on_switch_offline_and_fixture() {
        install_test_guards();
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client::new(tx);
        client.connect(Connection {
            url: "http://127.0.0.1:18643".into(),
            token: "tok".into(),
            profile: "ops".into(),
            ..Default::default()
        });
        client.event(Event::Connecting("dial".into()));
        client.event(Event::Connected);
        let mut roster_id = None;
        while let Ok(cmd) = rx.try_recv() {
            if let Command::Rpc { id, method, .. } = cmd
                && method == "profiles.list"
            {
                roster_id = Some(id);
            }
        }
        client.event(Event::Result {
            id: roster_id.expect("profiles.list rpc"),
            result: Ok(json!({ "profiles": [
                {"name": "ops", "last_session": null, "canonical_session": null, "worker_session": null},
                {"name": "plain", "last_session": null, "canonical_session": null, "worker_session": null}
            ] })),
        });

        let mut live = empty_live();
        live.cached_appearances.insert(
            "ops".into(),
            crate::live_client::ProfileAppearance {
                color: Some("teal".into()),
                shape: Some("orb:19".into()),
                ..Default::default()
            },
        );
        let (mut ws, mut shell) = (LoadedWorkspace::empty(None), ShellState::default());

        // Before `profiles.get_asset` completes: color + shape override only.
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert_eq!(
            ws.overview.avatar_override,
            Some(OverviewAvatar {
                color: Some("teal".into()),
                shape: Some(19),
                image_mime: None,
                image_bytes: None,
            })
        );

        // Once `profiles.get_asset` records a PNG data URL, re-projection sets image bytes.
        let unique_png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAAC";
        record_avatar_asset(&mut live, "ops".into(), unique_png.into());
        project_client(&client, &mut live, &mut ws, &mut shell);
        let first_arc = ws
            .overview
            .avatar_override
            .as_ref()
            .and_then(|ov| ov.image_bytes.clone())
            .expect("decoded png bytes");
        assert_eq!(
            ws.overview
                .avatar_override
                .as_ref()
                .and_then(|ov| ov.image_mime.as_deref()),
            Some("image/png")
        );

        // Second projection rebuilds `sidebar.agent_avatars` yet keeps `Arc::ptr_eq`.
        project_client(&client, &mut live, &mut ws, &mut shell);
        let second_arc = ws
            .overview
            .avatar_override
            .as_ref()
            .and_then(|ov| ov.image_bytes.clone())
            .expect("cached png bytes");
        assert!(Arc::ptr_eq(&first_arc, &second_arc));

        // Offline reset clears `avatar_override`.
        reset_offline_workspace(&mut ws, false);
        assert_eq!(ws.overview.avatar_override, None);

        // Switching to an agent without an override clears `avatar_override`.
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert!(ws.overview.avatar_override.is_some());
        assert!(client.new_agent_tab("plain"));
        project_client(&client, &mut live, &mut ws, &mut shell);
        assert_eq!(ws.overview.avatar_override, None);

        // Switching back to `ops` restores the override and preserves `Arc::ptr_eq`.
        assert!(client.new_agent_tab("ops"));
        project_client(&client, &mut live, &mut ws, &mut shell);
        let restored_arc = ws
            .overview
            .avatar_override
            .as_ref()
            .and_then(|ov| ov.image_bytes.clone())
            .expect("restored png bytes");
        assert!(Arc::ptr_eq(&first_arc, &restored_arc));

        // Fixture mode starts with `None` and `select_agent` clears any stale override.
        let mut fixture = LoadedWorkspace::from_value(&json!({
            "agents": [
                {"name": "default", "is_default": true},
                {"name": "other"}
            ],
            "sessions": []
        }))
        .unwrap();
        assert_eq!(fixture.overview.avatar_override, None);
        fixture.overview.avatar_override = Some(OverviewAvatar {
            color: Some("red".into()),
            ..Default::default()
        });
        assert!(fixture.select_agent("other", None));
        assert_eq!(fixture.overview.avatar_override, None);
    }
}
