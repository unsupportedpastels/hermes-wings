//! Tool-row `image_url` collection and attachment-image key formatting shared by [`super`].

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;

use wings_protocol::core::{Row, Tab};
use wings_transcript::model::{AttachmentImageFormat, TranscriptMessage, tool_image_attachment_id};

use super::{
    MAX_ACTIVE_IMAGES, MAX_BASE64_BYTES, MAX_DATA_URL_HEADER_BYTES, MAX_RESPONSE_BODY_BYTES,
    MediaThumbCache, build_read_data_url_path, compact_stored_key, has_control_chars, is_data_url,
    resolve_tab_profile, scoped_thumb_cache_key,
};

const RASTER_DATA_HEADERS: [&str; 5] = [
    "image/png;base64",
    "image/jpeg;base64",
    "image/jpg;base64",
    "image/webp;base64",
    "image/gif;base64",
];

/// Returns `true` when `raw` is a raster `data:image/*;base64,` URL or a filesystem/media path
/// accepted by [`super::build_read_data_url_path`], rejecting unsupported schemes such as
/// `http(s)://`, `file:///`, and inline SVG.
pub(crate) fn is_supported_tool_image_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESPONSE_BODY_BYTES || has_control_chars(trimmed) {
        return false;
    }
    if is_data_url(trimmed) {
        let Some((hdr, payload)) = trimmed.split_once(',') else {
            return false;
        };
        let Some(meta) = hdr.get(5..) else {
            return false;
        };
        return hdr.len() <= MAX_DATA_URL_HEADER_BYTES
            && !payload.is_empty()
            && payload.len() <= MAX_BASE64_BYTES
            && RASTER_DATA_HEADERS
                .iter()
                .any(|allowed| meta.eq_ignore_ascii_case(allowed));
    }
    build_read_data_url_path(trimmed).is_some()
}

/// Syncs `ToolCallItem::image_loading` and `Picture::failed` on `messages` against
/// `thumbs` and `retry` for `tab`, keeping the loading state while waiting for a retry.
/// Returns the first message whose state changed.
pub(super) fn sync_tool_image_loading(
    messages: &mut [TranscriptMessage],
    thumbs: &MediaThumbCache,
    retry: &super::remote::MediaRetryState,
    tab: Option<&Tab>,
    fallback_profile: Option<&str>,
    scope: Option<[u8; 32]>,
    connected: bool,
) -> Option<usize> {
    let profile = resolve_tab_profile(tab, fallback_profile);
    let mut loading_ids: HashSet<String> = HashSet::new();
    if connected && let Some(tab) = tab {
        for row in tab.rows() {
            let Some(url) = row_tool_image_url(row).filter(|u| is_supported_tool_image_url(u))
            else {
                continue;
            };
            let key = scoped_thumb_cache_key(url, profile, scope);
            let compact = compact_stored_key(key.as_ref());
            let active =
                thumbs.in_flight.contains(compact.as_ref()) || retry.is_waiting(compact.as_ref());
            if active && thumbs.get(key.as_ref()).is_none() {
                loading_ids.insert(tool_image_attachment_id(row.key));
            }
        }
    }
    let mut failed: HashSet<String> = HashSet::new();
    for row in tab.map(Tab::rows).unwrap_or_default() {
        if let Some(media) = crate::pictures::of_row(row).and_then(|_| row.media.first()) {
            let key = scoped_thumb_cache_key(&media.src, profile, scope);
            let compact = compact_stored_key(&key);
            let is_failed = (thumbs.failed.contains(compact.as_ref())
                || retry.is_permanent(compact.as_ref()))
                && !retry.is_waiting(compact.as_ref())
                && !thumbs.in_flight.contains(compact.as_ref());
            if is_failed {
                failed.insert(format_row_image_key(row.key, Some(0)));
            }
        }
    }
    let mut changed = crate::pictures::mark_failed(messages, &failed);
    for (idx, msg) in messages.iter_mut().enumerate() {
        for tool in &mut msg.tool_calls {
            let next = !loading_ids.is_empty()
                && tool
                    .image_attachment_id
                    .as_deref()
                    .is_some_and(|id| loading_ids.contains(id));
            if tool.image_loading != next {
                tool.image_loading = next;
                changed = Some(changed.map_or(idx, |first: usize| first.min(idx)));
            }
        }
    }
    changed
}

/// Returns the trimmed non-empty preview image URL carried on `row.tool`, if any.
pub(super) fn row_tool_image_url(row: &Row) -> Option<&str> {
    row.tool
        .as_ref()?
        .image_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Writes the deterministic `attachment_images` map key for a row image (`Some(idx)` for
/// `row.media[idx]`, `None` for `row.tool.image_url`) into `buf` without allocating for media.
pub(super) fn write_row_image_key(buf: &mut String, row_key: u64, media_idx: Option<usize>) {
    buf.clear();
    match media_idx {
        Some(idx) => {
            let _ = write!(buf, "row-{row_key}-media-{idx}");
        }
        None => buf.push_str(&tool_image_attachment_id(row_key)),
    }
}

/// Allocates the deterministic `attachment_images` map key for a row image.
pub(super) fn format_row_image_key(row_key: u64, media_idx: Option<usize>) -> String {
    match media_idx {
        Some(idx) => format!("row-{row_key}-media-{idx}"),
        None => tool_image_attachment_id(row_key),
    }
}

fn resolve_cached<'a>(
    src: &str,
    thumbs: &'a MediaThumbCache,
    profile: Option<&str>,
    scope: Option<[u8; 32]>,
) -> Option<(AttachmentImageFormat, &'a Arc<[u8]>)> {
    let key = scoped_thumb_cache_key(src, profile, scope);
    let thumb = thumbs.get(&key)?;
    let format = AttachmentImageFormat::from_mime(&thumb.mime)?;
    Some((format, &thumb.bytes))
}

/// Iterates cached raster images across both `row.media` and `row.tool.image_url` for `tab`.
pub(super) fn active_row_images<'a>(
    tab: &'a Tab,
    thumbs: &'a MediaThumbCache,
    profile: Option<&'a str>,
    scope: Option<[u8; 32]>,
) -> impl Iterator<Item = (u64, Option<usize>, AttachmentImageFormat, &'a Arc<[u8]>)> + 'a {
    tab.rows().iter().flat_map(move |row| {
        let row_key = row.key;
        let media_iter = row
            .media
            .iter()
            .enumerate()
            .filter_map(move |(idx, media)| {
                if media.kind != "image" || media.src.trim().is_empty() {
                    return None;
                }
                let (format, bytes) = resolve_cached(&media.src, thumbs, profile, scope)?;
                Some((row_key, Some(idx), format, bytes))
            });
        let tool_item = row_tool_image_url(row)
            .and_then(|url| resolve_cached(url, thumbs, profile, scope))
            .map(|(format, bytes)| (row_key, None, format, bytes));
        media_iter.chain(tool_item)
    })
}

/// Collects `(attachment_id, src, is_tool_image)` tuples for every image row in `tab`
/// (newest first). `is_tool_image` is `true` for `row.tool.image_url` and `false` for
/// `row.media` (such as generated `image_generate` pictures and attachments).
pub(super) fn collect_row_image_entries(tab: &Tab) -> Vec<(String, &str, bool)> {
    let mut out = Vec::new();
    for row in tab.rows().iter().rev() {
        if let Some(url) = row_tool_image_url(row) {
            out.push((format_row_image_key(row.key, None), url, true));
        }
        for (idx, media) in row.media.iter().enumerate().rev() {
            if media.kind == "image" && !media.src.trim().is_empty() {
                out.push((
                    format_row_image_key(row.key, Some(idx)),
                    media.src.as_str(),
                    false,
                ));
            }
        }
    }
    out
}

/// Collects up to `MAX_ACTIVE_IMAGES` deduplicated image sources across `row.media` and
/// `row.tool.image_url` from the displayed tab in chronological order.
pub(super) fn collect_image_sources(tab: Option<&Tab>) -> Vec<String> {
    let Some(tab) = tab else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut rev = Vec::new();
    for row in tab.rows().iter().rev() {
        if let Some(url) = row_tool_image_url(row)
            && seen.insert(url)
        {
            rev.push(url.to_owned());
            if rev.len() == MAX_ACTIVE_IMAGES {
                rev.reverse();
                return rev;
            }
        }
        for media in row.media.iter().rev() {
            if media.kind == "image"
                && !media.src.trim().is_empty()
                && seen.insert(media.src.as_str())
            {
                rev.push(media.src.clone());
                if rev.len() == MAX_ACTIVE_IMAGES {
                    rev.reverse();
                    return rev;
                }
            }
        }
    }
    rev.reverse();
    rev
}
