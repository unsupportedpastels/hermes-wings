//! Bounded storage (TTL, file count, total bytes) and sliding-window rate
//! limiting for temporary clipboard images written by `guest.clipboard`
//! `saveImage` into `<config_dir>/composer-images/`.

use super::{
    BAD_FMT, CLIPBOARD_DENIED_ERR, MAX_SAVE_BYTES, NO_CLIP_IMG, NOT_DIR, TOO_BIG,
    ensure_private_dir, err_val, extract_clipboard_image, is_real_dir, ok_or, os_denied,
    sanitize_error_message, write_unique_0600,
};
use gpui::ClipboardItem;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wings_platform::app_log;

const CLIP_PREFIX: &str = "composer_";
const CLIP_EXTS: [&str; 5] = [".png", ".jpg", ".webp", ".gif", ".bmp"];
const RATE_MAX_SAVES: usize = 10;
const RATE_WINDOW: Duration = Duration::from_secs(10);
const RATE_LIMITED_ERR: &str = "Too many clipboard images saved; please wait a moment.";

#[derive(Clone, Copy)]
struct PrunePolicy {
    max_files: usize,
    max_bytes: u64,
    max_age: Duration,
}

const DEFAULT_POLICY: PrunePolicy = PrunePolicy {
    max_files: 64,
    max_bytes: 128 * 1024 * 1024,
    max_age: Duration::from_secs(24 * 60 * 60),
};

struct SaveRateLimiter {
    max_saves: usize,
    window: Duration,
    stamps: VecDeque<Instant>,
}

impl SaveRateLimiter {
    const fn new(max_saves: usize, window: Duration) -> Self {
        Self {
            max_saves,
            window,
            stamps: VecDeque::new(),
        }
    }

    fn evict_expired(&mut self, now: Instant) {
        while self
            .stamps
            .front()
            .is_some_and(|&t| now.saturating_duration_since(t) >= self.window)
        {
            self.stamps.pop_front();
        }
    }

    fn is_limited(&mut self, now: Instant) -> bool {
        self.evict_expired(now);
        self.stamps.len() >= self.max_saves
    }

    fn try_record(&mut self, now: Instant) -> bool {
        if self.is_limited(now) {
            return false;
        }
        self.stamps.push_back(now);
        true
    }
}

static RATE_LIMITER: Mutex<SaveRateLimiter> =
    Mutex::new(SaveRateLimiter::new(RATE_MAX_SAVES, RATE_WINDOW));
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Reads and extracts a clipboard image only when under the `saveImage` rate
/// limit, charging a slot only after a valid image is extracted.
pub(super) fn take_rate_limited_image(
    read: impl FnOnce() -> Option<ClipboardItem>,
) -> Result<(&'static str, Vec<u8>), &'static str> {
    let limited = {
        RATE_LIMITER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_limited(Instant::now())
    };
    if limited {
        return Err(RATE_LIMITED_ERR);
    }
    let pair = extract_clipboard_image(read())?;
    let recorded = {
        RATE_LIMITER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_record(Instant::now())
    };
    ok_or(recorded, RATE_LIMITED_ERR).map(|()| pair)
}

/// Persists a clipboard image into `<config_dir>/composer-images/` after
/// pruning expired/excess `composer_*` files under a process-wide write lock.
pub(super) fn write_clipboard_image(ext: &str, bytes: &[u8]) -> Value {
    if os_denied() {
        return err_val(CLIPBOARD_DENIED_ERR);
    }
    let Some(base) = app_log::config_dir() else {
        return err_val("Application data directory is unavailable.");
    };
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let res = ensure_private_dir(&base).and_then(|()| {
        let dir = base.join("composer-images");
        ensure_private_dir(&dir)?;
        write_clipboard_image_in(&dir, ext, bytes)
    });
    match res {
        Ok(p) => json!({ "ok": true, "path": p.to_string_lossy() }),
        Err(e) => err_val(&sanitize_error_message(&e, &[])),
    }
}

pub(super) fn write_clipboard_image_in(
    dir: &Path,
    ext: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    write_clipboard_image_with_policy(dir, ext, bytes, SystemTime::now(), DEFAULT_POLICY)
}

fn write_clipboard_image_with_policy(
    dir: &Path,
    ext: &str,
    bytes: &[u8],
    now: SystemTime,
    policy: PrunePolicy,
) -> Result<PathBuf, String> {
    ok_or(!bytes.is_empty(), NO_CLIP_IMG)?;
    ok_or(bytes.len() <= MAX_SAVE_BYTES, TOO_BIG)?;
    let ok_ext = matches!(ext, "png" | "jpg" | "webp" | "gif" | "bmp");
    let msg = if ok_ext { NOT_DIR } else { BAD_FMT };
    ok_or(ok_ext && is_real_dir(dir), msg)?;
    prune_in(dir, bytes.len() as u64, now, policy);
    let ts = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    write_unique_0600(dir, |t| format!("{CLIP_PREFIX}{ts}_{t}.{ext}"), bytes)
        .map_err(|e| e.to_string())
}

fn is_composer_image_name(name: &str) -> bool {
    name.starts_with(CLIP_PREFIX) && CLIP_EXTS.iter().any(|ext| name.ends_with(ext))
}

fn parse_name_order(name: &str) -> (u64, u64) {
    let Some(rest) = name.strip_prefix(CLIP_PREFIX) else {
        return (0, 0);
    };
    let Some((ts_str, tail)) = rest.split_once('_') else {
        return (0, 0);
    };
    let ts = ts_str.parse::<u64>().unwrap_or(0);
    let seq = tail
        .split('-')
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    (ts, seq)
}

struct ClipEntry {
    path: PathBuf,
    size: u64,
    mtime: SystemTime,
    order: (u64, u64),
    name: String,
}

fn prune_in(dir: &Path, incoming_bytes: u64, now: SystemTime, policy: PrunePolicy) {
    let dir = dir.components().as_path();
    if !is_real_dir(dir) {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut kept = Vec::new();
    let mut total_bytes = 0u64;
    for entry in read.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_composer_image_name(&name) {
            continue;
        }
        let path = dir.join(&name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if now
            .duration_since(mtime)
            .is_ok_and(|age| age > policy.max_age)
        {
            if is_real_dir(dir) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        let order = parse_name_order(&name);
        kept.push(ClipEntry {
            path,
            size,
            mtime,
            order,
            name,
        });
    }
    let max_files = policy
        .max_files
        .saturating_sub(usize::from(incoming_bytes > 0));
    let max_bytes = policy.max_bytes.saturating_sub(incoming_bytes);
    if kept.len() <= max_files && total_bytes <= max_bytes {
        return;
    }
    kept.sort_by(|a, b| {
        (a.mtime, a.order, a.name.as_str()).cmp(&(b.mtime, b.order, b.name.as_str()))
    });
    let mut remaining = kept.len();
    for item in kept {
        if remaining <= max_files && total_bytes <= max_bytes {
            break;
        }
        if !is_real_dir(dir) {
            break;
        }
        let is_file = fs::symlink_metadata(&item.path).is_ok_and(|m| m.file_type().is_file());
        if !is_file {
            continue;
        }
        let gone = match fs::remove_file(&item.path) {
            Ok(()) => true,
            Err(e) => e.kind() == ErrorKind::NotFound,
        };
        if gone {
            remaining -= 1;
            total_bytes = total_bytes.saturating_sub(item.size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wings-clip-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_named(dir: &Path, name: &str, body: &[u8], mtime: SystemTime) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(body).unwrap();
        f.set_modified(mtime).unwrap();
        path
    }

    #[test]
    fn prunes_by_ttl_count_and_bytes_without_touching_foreign_or_symlink_entries() {
        let dir = temp_dir("prune");
        let now = SystemTime::now();
        let old = write_named(
            &dir,
            "composer_10_1-1-00000001.png",
            b"aaaa",
            now - Duration::from_secs(120),
        );
        let fresh1 = write_named(&dir, "composer_20_1-9-00000002.png", b"bbbb", now);
        let fresh2 = write_named(&dir, "composer_20_1-10-00000003.png", b"cccc", now);
        let future = write_named(
            &dir,
            "composer_30_1-11-00000004.png",
            b"dddd",
            now + Duration::from_secs(30),
        );
        let foreign = write_named(&dir, "keep.png", b"zzzz", now - Duration::from_secs(600));
        #[cfg(unix)]
        let link = {
            let p = dir.join("composer_1_1-0-00000000.png");
            std::os::unix::fs::symlink(&foreign, &p).unwrap();
            p
        };

        // TTL expires `old`; count cap 3 retains `fresh2`, `future`, and the newly written file.
        let count_policy = PrunePolicy {
            max_files: 3,
            max_bytes: 1024,
            max_age: Duration::from_secs(60),
        };
        let created =
            write_clipboard_image_with_policy(&dir, "png", b"eeee", now, count_policy).unwrap();
        assert!(!old.exists());
        assert!(!fresh1.exists());
        assert!(fresh2.exists() && future.exists() && created.exists());
        assert!(foreign.exists() && fs::read(&foreign).unwrap() == b"zzzz");
        #[cfg(unix)]
        assert!(fs::symlink_metadata(&link).is_ok());

        // Byte cap 8 with incoming 4 keeps only 4 bytes of existing files (`future` + new file).
        let byte_policy = PrunePolicy {
            max_files: 16,
            max_bytes: 8,
            max_age: Duration::from_secs(3600),
        };
        let newest =
            write_clipboard_image_with_policy(&dir, "png", b"ffff", now, byte_policy).unwrap();
        assert!(!fresh2.exists() && !created.exists());
        assert!(future.exists() && newest.exists());
        assert!(foreign.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rate_limiter_enforces_sliding_window() {
        let t0 = Instant::now();
        let mut lim = SaveRateLimiter::new(2, Duration::from_secs(10));
        assert!(!lim.is_limited(t0));
        assert!(lim.try_record(t0));
        assert!(lim.try_record(t0 + Duration::from_secs(1)));
        assert!(lim.is_limited(t0 + Duration::from_secs(2)));
        assert!(!lim.try_record(t0 + Duration::from_secs(9)));
        assert!(!lim.is_limited(t0 + Duration::from_secs(10)));
        assert!(lim.try_record(t0 + Duration::from_secs(10)));
    }
}
