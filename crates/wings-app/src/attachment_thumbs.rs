//! Off-thread thumbnail decode queue and content-keyed deduplication for staged
//! composer and inline prompt-edit image attachments.
//!
//! Live chips are identified by `Local::id` (`live-att-{id}`), while decoded
//! `RenderImage` instances are deduplicated by `(sha256, byte_len)` using weak
//! references so identical images share one allocation and are freed as soon as
//! the last chip referencing them leaves the composer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use gpui::{App, BorrowAppContext, Global, ImageFormat, RenderImage, WeakEntity};
use wings_composer::attachments::{
    MAX_PREVIEW_BYTES, MAX_PREVIEW_CACHE_ENTRIES, attachment_preview, can_decode_preview_header,
    clear_attachment_preview, decode_attachment_preview, set_attachment_preview,
};
use wings_composer::model::AttachmentChip;
use wings_protocol::core::Attachment;

use crate::globals::ProtocolClientGlobal;
use crate::live_client::helpers::displayed_tab;
use crate::upstream::bridge_ops::themes::open_regular_readonly;
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::guess_mime_for_path;

/// Cap on remembered undecodable content keys for non-live jobs.
const MAX_FAILED_KEYS: usize = 256;

type ContentKey = ([u8; 32], usize);

static NEXT_EDIT_ID: AtomicU64 = AtomicU64::new(1);
static LIVE_EDIT_IDS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

fn live_edits() -> std::sync::MutexGuard<'static, HashSet<u64>> {
    LIVE_EDIT_IDS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Stable chip identifier for a live protocol attachment.
pub(crate) fn live_chip_id(local_id: u64) -> String {
    format!("live-att-{local_id}")
}

/// Stable preview cache identifier for an image added to an inline prompt edit.
pub(crate) fn edit_chip_id(edit_id: u64) -> String {
    format!("edit-att-{edit_id}")
}

/// Allocates a process-unique identifier for an inline prompt-edit image.
pub(crate) fn next_edit_id() -> u64 {
    NEXT_EDIT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Removes an inline prompt-edit image from the live set and frees its thumbnail.
pub(crate) fn release_edit_image(edit_id: u64) {
    live_edits().remove(&edit_id);
    clear_attachment_preview(&edit_chip_id(edit_id));
}

/// Clears cached previews for `chips` (used when replacing fixture composer state).
pub(crate) fn clear_chips(chips: &[AttachmentChip]) {
    for chip in chips {
        clear_attachment_preview(&chip.id);
    }
}

fn format_for_mime(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/webp" => Some(ImageFormat::Webp),
        "image/gif" => Some(ImageFormat::Gif),
        _ => None,
    }
}

fn digest_bytes(data: &[u8]) -> [u8; 32] {
    let hex = wings_protocol::groups::attachments::sha256_hex(data);
    let nib = |b: u8| match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    };
    let mut out = [0u8; 32];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (dst, chunk) in out.iter_mut().zip(pairs) {
        *dst = (nib(chunk[0]) << 4) | nib(chunk[1]);
    }
    out
}

#[derive(Clone)]
enum Target {
    Live(u64),
    Edit(u64),
    Fixture {
        id: String,
        ws: WeakEntity<WingsWorkspace>,
    },
}

impl Target {
    fn chip_id(&self) -> String {
        match self {
            Self::Live(id) => live_chip_id(*id),
            Self::Edit(id) => edit_chip_id(*id),
            Self::Fixture { id, .. } => id.clone(),
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Live(a), Self::Live(b)) | (Self::Edit(a), Self::Edit(b)) => a == b,
            (Self::Fixture { id: a, ws: wa }, Self::Fixture { id: b, ws: wb }) => {
                a == b && wa.entity_id() == wb.entity_id()
            }
            _ => false,
        }
    }

    fn is_active(&self, cx: &App) -> bool {
        match self {
            Self::Live(id) => live_contains(cx, *id),
            Self::Edit(id) => live_edits().contains(id),
            Self::Fixture { id, ws } => ws.upgrade().is_some_and(|e| {
                e.read(cx)
                    .workspace
                    .composer
                    .attachments
                    .iter()
                    .any(|c| c.id == *id)
            }),
        }
    }
}

enum DecodeSource {
    Bytes(ImageFormat, Vec<u8>),
    Path(ImageFormat, PathBuf),
}

struct DecodeJob {
    key: Option<ContentKey>,
    target: Option<Target>,
    source: DecodeSource,
}

#[derive(Default)]
struct AttachmentThumbState {
    tracked_live: HashMap<u64, ContentKey>,
    by_digest: HashMap<ContentKey, Weak<RenderImage>>,
    in_flight: HashMap<ContentKey, Vec<Target>>,
    failed: HashSet<ContentKey>,
    queue: VecDeque<DecodeJob>,
    running: bool,
    pump_scheduled: bool,
}

impl Global for AttachmentThumbState {}

fn live_contains(cx: &App, local_id: u64) -> bool {
    cx.try_global::<ProtocolClientGlobal>().is_some_and(|g| {
        g.0.tabs
            .iter()
            .any(|t| t.edit_files().iter().any(|f| f.id() == local_id))
    })
}

/// Reconciles cached previews against all open live tabs and schedules serial
/// off-thread decodes for missing image thumbnails on `displayed`.
pub(crate) fn sync_live_previews(displayed: Option<u64>, cx: &mut App) {
    let has_any = cx
        .try_global::<ProtocolClientGlobal>()
        .is_some_and(|g| g.0.tabs.iter().any(|t| !t.edit_files().is_empty()));
    let has_tracked = cx
        .try_global::<AttachmentThumbState>()
        .is_some_and(|s| !s.tracked_live.is_empty());
    if !has_any && !has_tracked {
        return;
    }

    // Collect stale live IDs first so we never hold two global borrows at once.
    let stale: Vec<u64> = cx
        .try_global::<AttachmentThumbState>()
        .map(|s| {
            s.tracked_live
                .keys()
                .copied()
                .filter(|id| !live_contains(cx, *id))
                .collect()
        })
        .unwrap_or_default();

    if !stale.is_empty() {
        cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
            for id in stale {
                state.tracked_live.remove(&id);
                clear_attachment_preview(&live_chip_id(id));
            }
            state.by_digest.retain(|_, weak| weak.strong_count() > 0);
            let active_keys: HashSet<ContentKey> = state
                .tracked_live
                .values()
                .copied()
                .chain(state.in_flight.keys().copied())
                .collect();
            state.failed.retain(|k| active_keys.contains(k));
        });
    }

    // Snapshot candidate metadata from the displayed tab (bounded by cache cap to avoid thrash).
    let candidates: Vec<(u64, ContentKey, &'static str, usize)> = cx
        .try_global::<ProtocolClientGlobal>()
        .and_then(|g| displayed_tab(&g.0, displayed))
        .map(|tab| {
            tab.edit_files()
                .iter()
                .filter_map(|f| {
                    let digest = f.image_digest()?;
                    let raw = f.raw_image.as_deref()?;
                    let mime = guess_mime_for_path(Path::new(&f.name));
                    Some((f.id(), (digest, f.size), mime, raw.len()))
                })
                .take(MAX_PREVIEW_CACHE_ENTRIES)
                .collect()
        })
        .unwrap_or_default();

    if candidates.is_empty() {
        return;
    }

    let mut need_bytes: Vec<(u64, ContentKey, ImageFormat)> = Vec::new();
    let mut refreshed = false;
    cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        state.by_digest.retain(|_, weak| weak.strong_count() > 0);
        for &(local_id, key, mime, raw_len) in &candidates {
            state.tracked_live.insert(local_id, key);
            let Some(fmt) = format_for_mime(mime) else {
                continue;
            };
            let chip_id = live_chip_id(local_id);
            if attachment_preview(&chip_id).is_some() {
                continue;
            }
            if let Some(existing) = state.by_digest.get(&key).and_then(Weak::upgrade) {
                set_attachment_preview(&chip_id, existing);
                refreshed = true;
                continue;
            }
            if state.failed.contains(&key) {
                continue;
            }
            if raw_len == 0 || raw_len > MAX_PREVIEW_BYTES {
                state.failed.insert(key);
                continue;
            }
            let target = Target::Live(local_id);
            if let Some(waiters) = state.in_flight.get_mut(&key) {
                if !waiters.iter().any(|w| w.same(&target)) {
                    waiters.push(target);
                }
                continue;
            }
            need_bytes.push((local_id, key, fmt));
        }
    });

    if refreshed {
        cx.refresh_windows();
    }
    if need_bytes.is_empty() {
        return;
    }

    // Validate headers before cloning bytes off the protocol global.
    let mut to_enqueue: Vec<(u64, ContentKey, ImageFormat, Vec<u8>)> = Vec::new();
    let mut header_rejected: Vec<ContentKey> = Vec::new();
    if let Some(client) = cx.try_global::<ProtocolClientGlobal>()
        && let Some(tab) = displayed_tab(&client.0, displayed)
    {
        for (local_id, key, fmt) in need_bytes {
            let Some(raw) = tab
                .edit_files()
                .iter()
                .find(|f| f.id() == local_id)
                .and_then(|f| f.raw_image.as_deref())
            else {
                continue;
            };
            if can_decode_preview_header(fmt, raw) {
                to_enqueue.push((local_id, key, fmt, raw.to_vec()));
            } else {
                header_rejected.push(key);
            }
        }
    }

    let mut start = false;
    cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        for key in header_rejected {
            state.failed.insert(key);
        }
        for (local_id, key, fmt, data) in to_enqueue {
            let target = Target::Live(local_id);
            if let Some(waiters) = state.in_flight.get_mut(&key) {
                if !waiters.iter().any(|w| w.same(&target)) {
                    waiters.push(target);
                }
                continue;
            }
            if state.failed.contains(&key) {
                continue;
            }
            state.in_flight.insert(key, vec![target]);
            state.queue.push_back(DecodeJob {
                key: Some(key),
                target: None,
                source: DecodeSource::Bytes(fmt, data),
            });
        }
        start = !state.running && !state.pump_scheduled && !state.queue.is_empty();
        if start {
            state.pump_scheduled = true;
        }
    });
    if start {
        cx.defer(pump);
    }
}

/// Schedules an off-thread thumbnail decode for a fixture-mode pasted image.
pub(crate) fn schedule_fixture_bytes(
    chip_id: String,
    mime: &str,
    bytes: Vec<u8>,
    ws: WeakEntity<WingsWorkspace>,
    cx: &mut App,
) {
    let Some(fmt) = format_for_mime(mime) else {
        return;
    };
    if !can_decode_preview_header(fmt, &bytes) {
        return;
    }
    enqueue_direct(
        Target::Fixture { id: chip_id, ws },
        DecodeSource::Bytes(fmt, bytes),
        cx,
    );
}

/// Schedules an off-thread thumbnail decode for a fixture-mode dropped/picked image path.
pub(crate) fn schedule_fixture_path(
    chip_id: String,
    path: PathBuf,
    ws: WeakEntity<WingsWorkspace>,
    cx: &mut App,
) {
    let Some(fmt) = format_for_mime(guess_mime_for_path(&path)) else {
        return;
    };
    enqueue_direct(
        Target::Fixture { id: chip_id, ws },
        DecodeSource::Path(fmt, path),
        cx,
    );
}

/// Schedules an off-thread thumbnail decode for an image added to an inline prompt edit.
pub(crate) fn schedule_edit_image(edit_id: u64, attachment: &Attachment, cx: &mut App) {
    let source = match attachment {
        Attachment::Bytes { name, data } => {
            let Some(fmt) = format_for_mime(guess_mime_for_path(Path::new(name))) else {
                return;
            };
            if !can_decode_preview_header(fmt, data) {
                return;
            }
            DecodeSource::Bytes(fmt, data.clone())
        }
        Attachment::Path(path) => {
            let Some(fmt) = format_for_mime(guess_mime_for_path(path)) else {
                return;
            };
            DecodeSource::Path(fmt, path.clone())
        }
    };
    live_edits().insert(edit_id);
    enqueue_direct(Target::Edit(edit_id), source, cx);
}

fn enqueue_direct(target: Target, source: DecodeSource, cx: &mut App) {
    let start = cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        state.queue.push_back(DecodeJob {
            key: None,
            target: Some(target),
            source,
        });
        let go = !state.running && !state.pump_scheduled;
        if go {
            state.pump_scheduled = true;
        }
        go
    });
    if start {
        cx.defer(pump);
    }
}

fn read_bounded_image(path: &Path) -> Option<Vec<u8>> {
    let (file, len) = open_regular_readonly(path).ok()?;
    if len == 0 || len > MAX_PREVIEW_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity(len as usize);
    file.take(MAX_PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= MAX_PREVIEW_BYTES).then_some(buf)
}

fn run_decode(
    source: DecodeSource,
    key: Option<ContentKey>,
) -> Option<(ContentKey, Arc<RenderImage>)> {
    let (fmt, data) = match source {
        DecodeSource::Bytes(fmt, data) => (fmt, data),
        DecodeSource::Path(fmt, path) => (fmt, read_bounded_image(&path)?),
    };
    let rendered = decode_attachment_preview(fmt, &data)?;
    let key = key.unwrap_or_else(|| (digest_bytes(&data), data.len()));
    Some((key, rendered))
}

fn pop_next_active(cx: &mut App) -> Option<DecodeJob> {
    loop {
        let popped = cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
            let job = state.queue.pop_front()?;
            let waiters = job.key.and_then(|k| state.in_flight.get(&k).cloned());
            Some((job, waiters))
        })?;
        let (job, waiters) = popped;
        let active = match (job.key, job.target.as_ref(), waiters.as_deref()) {
            (Some(_), _, Some(list)) => list.iter().any(|t| t.is_active(cx)),
            (_, Some(target), _) => target.is_active(cx),
            _ => false,
        };
        if active {
            return Some(job);
        }
        if let Some(key) = job.key {
            cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
                state.in_flight.remove(&key);
            });
        }
    }
}

fn pump(cx: &mut App) {
    let already_running = cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        state.pump_scheduled = false;
        state.running
    });
    if already_running {
        return;
    }
    let Some(job) = pop_next_active(cx) else {
        return;
    };
    cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        state.running = true;
    });
    let DecodeJob {
        key,
        target,
        source,
    } = job;
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move { run_decode(source, key) })
            .await;
        cx.update(|cx| finish_job(key, target, result, cx));
    })
    .detach();
}

fn finish_job(
    key: Option<ContentKey>,
    direct_target: Option<Target>,
    result: Option<(ContentKey, Arc<RenderImage>)>,
    cx: &mut App,
) {
    let mut targets: Vec<Target> = key
        .and_then(|k| {
            cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
                state.in_flight.remove(&k)
            })
        })
        .unwrap_or_default();
    if let Some(t) = direct_target {
        targets.push(t);
    }
    let active: Vec<Target> = targets.into_iter().filter(|t| t.is_active(cx)).collect();
    let mut refreshed = false;
    cx.update_default_global::<AttachmentThumbState, _>(|state, _| {
        state.running = false;
        state.by_digest.retain(|_, weak| weak.strong_count() > 0);
        match result {
            Some((resolved_key, rendered)) if !active.is_empty() => {
                let shared = state
                    .by_digest
                    .get(&resolved_key)
                    .and_then(Weak::upgrade)
                    .unwrap_or(rendered);
                state
                    .by_digest
                    .insert(resolved_key, Arc::downgrade(&shared));
                for target in &active {
                    set_attachment_preview(&target.chip_id(), Arc::clone(&shared));
                }
                refreshed = true;
            }
            Some(_) => {}
            None => {
                if let Some(failed_key) = key.filter(|_| !active.is_empty()) {
                    if state.failed.len() >= MAX_FAILED_KEYS {
                        state.failed.clear();
                    }
                    state.failed.insert(failed_key);
                }
            }
        }
    });
    if refreshed {
        cx.refresh_windows();
    }
    pump(cx);
}

#[cfg(test)]
pub(crate) fn pending_decode_count(cx: &App) -> usize {
    cx.try_global::<AttachmentThumbState>()
        .map_or(0, |s| usize::from(s.running) + s.queue.len())
}

#[cfg(test)]
#[path = "attachment_thumbs_tests.rs"]
mod tests;
