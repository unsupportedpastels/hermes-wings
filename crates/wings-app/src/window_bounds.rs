//! Persistent desktop window size, position, and mode (`wings-window-bounds.json`).
//!
//! Stored beside `wings-prefs.json` under `wings_platform::app_log::config_dir()`
//! using atomic `0600` writes and symlink-safe, size-bounded reads. Bypassed under
//! test/isolation guards and `--state`, `--fixture`, `--size`, or `WINGS_WINDOW_*`.
use std::cell::Cell;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Pixels, Window, WindowBounds, WindowHandle, WindowOptions, point, px,
    size,
};
use serde_json::{Map, Value, json};
use wings_protocol::credentials::os_keychain_denied;
use wings_webview::guards::real_web_view_denied;

use crate::RuntimeOptions;
use crate::bootstrap::{
    FALLBACK_DISPLAY_HEIGHT, FALLBACK_DISPLAY_WIDTH, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    window_options_for_size,
};
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::workspace::WingsWorkspace;

/// File name persisted inside `wings_platform::app_log::config_dir()`.
pub const WINDOW_BOUNDS_FILE_NAME: &str = "wings-window-bounds.json";
/// Current on-disk schema version.
pub const WINDOW_BOUNDS_SCHEMA_VERSION: u64 = 1;
/// Maximum accepted file size for `wings-window-bounds.json` in bytes.
pub const MAX_WINDOW_BOUNDS_BYTES: u64 = 4096;
/// Maximum accepted saved window width or height in logical pixels.
pub const MAX_WINDOW_DIM: f32 = 16_384.0;
/// Maximum accepted absolute saved window origin coordinate in logical pixels.
pub const MAX_WINDOW_COORD: f32 = 65_536.0;
/// Cascade offset applied per existing workspace window when opening another.
pub const CASCADE_OFFSET: f32 = 24.0;
const MAX_CASCADE_STEPS: usize = 64;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const SAVE_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
// GPUI 0.3.0 invokes `platform_window.toggle_fullscreen()` synchronously inside
// `Window::new` before `build_root_view` and the first draw. Restore fullscreen
// as `Maximized` on macOS (keeping the saved inner rect) to avoid blank Spaces.
const RESTORE_FULLSCREEN_DIRECTLY: bool = !cfg!(target_os = "macos");

/// Persisted window presentation mode matching [`gpui::WindowBounds`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Windowed,
    Maximized,
    Fullscreen,
}
impl WindowMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Windowed => "windowed",
            Self::Maximized => "maximized",
            Self::Fullscreen => "fullscreen",
        }
    }
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "windowed" => Some(Self::Windowed),
            "maximized" => Some(Self::Maximized),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }
}
/// Persisted window frame in logical pixels (inner restore rect for
/// `Maximized` and `Fullscreen`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedWindowBounds {
    pub mode: WindowMode,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
fn norm_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}
impl SavedWindowBounds {
    /// Converts `wb` into a validated snapshot, rejecting non-finite,
    /// sub-minimum, or absurd coordinates.
    pub fn from_valid_window_bounds(wb: WindowBounds) -> Option<Self> {
        let (mode, rect) = match wb {
            WindowBounds::Windowed(b) => (WindowMode::Windowed, b),
            WindowBounds::Maximized(b) => (WindowMode::Maximized, b),
            WindowBounds::Fullscreen(b) => (WindowMode::Fullscreen, b),
        };
        let candidate = Self {
            mode,
            x: norm_zero(f32::from(rect.origin.x)),
            y: norm_zero(f32::from(rect.origin.y)),
            width: norm_zero(f32::from(rect.size.width)),
            height: norm_zero(f32::from(rect.size.height)),
        };
        candidate.is_valid_for_live_save().then_some(candidate)
    }
    /// Returns `true` when all fields are finite, positive, and within storage caps.
    pub fn is_valid_for_storage(self) -> bool {
        let finite = [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f32::is_finite);
        finite
            && self.width > 0.0
            && self.height > 0.0
            && self.width <= MAX_WINDOW_DIM
            && self.height <= MAX_WINDOW_DIM
            && self.x.abs() <= MAX_WINDOW_COORD
            && self.y.abs() <= MAX_WINDOW_COORD
    }
    /// Returns `true` when the snapshot also meets Wings' minimum window size.
    pub fn is_valid_for_live_save(self) -> bool {
        self.is_valid_for_storage()
            && self.width >= MIN_WINDOW_WIDTH
            && self.height >= MIN_WINDOW_HEIGHT
    }
    /// Converts this frame into a [`WindowBounds`], downgrading `Fullscreen` to
    /// `Maximized` when `allow_fullscreen` is `false`.
    pub fn to_window_bounds(self, allow_fullscreen: bool) -> WindowBounds {
        let rect = self.rect();
        match self.mode {
            WindowMode::Windowed => WindowBounds::Windowed(rect),
            WindowMode::Maximized => WindowBounds::Maximized(rect),
            WindowMode::Fullscreen if allow_fullscreen => WindowBounds::Fullscreen(rect),
            WindowMode::Fullscreen => WindowBounds::Maximized(rect),
        }
    }
    fn rect(self) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.x), px(self.y)),
            size(px(self.width), px(self.height)),
        )
    }
}
/// Geometry of an available display used for display-aware restore clamping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayRect {
    pub full: Bounds<Pixels>,
    pub visible: Bounds<Pixels>,
    pub is_primary: bool,
}
/// Clamped restoration output pairing a [`WindowBounds`] with the matched
/// display index in the input slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedWindowBounds {
    pub window_bounds: WindowBounds,
    pub display_index: Option<usize>,
    pub restored: SavedWindowBounds,
}
/// Returns `true` when test or sandbox isolation guards forbid disk I/O.
pub fn is_isolated() -> bool {
    cfg!(test)
        || wings_platform::real_web_view_denied()
        || real_web_view_denied()
        || os_keychain_denied()
}
fn has_window_env_override() -> bool {
    std::env::vars_os()
        .any(|(k, v)| !v.is_empty() && k.to_str().is_some_and(|n| n.starts_with("WINGS_WINDOW_")))
}
/// Returns `true` when reading and writing `wings-window-bounds.json` is allowed.
pub fn persistence_enabled_for(options: &RuntimeOptions) -> bool {
    persistence_enabled_with(options, is_isolated(), has_window_env_override())
}
pub(crate) fn persistence_enabled_with(
    options: &RuntimeOptions,
    isolated: bool,
    env_override: bool,
) -> bool {
    !isolated
        && !env_override
        && options.state_preset.is_none()
        && !options.fixture_mode
        && options.fixture_path.is_none()
        && options.window_size.is_none()
}
/// Default `wings-window-bounds.json` path, or `None` under isolation guards.
pub fn default_path() -> Option<PathBuf> {
    (!is_isolated())
        .then(wings_platform::app_log::config_dir)
        .flatten()
        .map(|dir| dir.join(WINDOW_BOUNDS_FILE_NAME))
}
fn invalid_input(msg: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, msg.into())
}
pub(crate) fn split_bounds_path(path: &Path) -> io::Result<(&Path, PathBuf)> {
    let raw = path.to_string_lossy();
    let (Some(name), Some(raw_parent)) = (path.file_name(), path.parent()) else {
        return Err(invalid_input("invalid window bounds path"));
    };
    let parent = raw_parent.components().as_path();
    let bad_tail = raw.ends_with(['/', '\\']) || raw.ends_with("/.") || raw.ends_with("\\.");
    if raw.is_empty() || raw.contains('\0') || bad_tail || !parent.is_absolute() {
        return Err(invalid_input("invalid window bounds path"));
    }
    Ok((parent, parent.join(name)))
}
/// Serializes `bounds` into the version-1 JSON object format.
pub fn serialize_json(bounds: SavedWindowBounds) -> io::Result<Vec<u8>> {
    if !bounds.is_valid_for_storage() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "bounds out of range",
        ));
    }
    let payload = json!({
        "version": WINDOW_BOUNDS_SCHEMA_VERSION,
        "mode": bounds.mode.as_str(),
        "x": f64::from(norm_zero(bounds.x)),
        "y": f64::from(norm_zero(bounds.y)),
        "width": f64::from(norm_zero(bounds.width)),
        "height": f64::from(norm_zero(bounds.height)),
    });
    let body = serde_json::to_vec_pretty(&payload)
        .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if body.len() as u64 > MAX_WINDOW_BOUNDS_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "too large"));
    }
    Ok(body)
}
/// Parses and validates a version-1 `wings-window-bounds.json` payload, clamping
/// positive sub-minimum dimensions up to `MIN_WINDOW_WIDTH x MIN_WINDOW_HEIGHT`.
pub fn parse_json_bytes(bytes: &[u8]) -> Option<SavedWindowBounds> {
    if bytes.len() as u64 > MAX_WINDOW_BOUNDS_BYTES {
        return None;
    }
    let obj: Map<String, Value> = serde_json::from_slice(bytes).ok()?;
    if obj.get("version").and_then(Value::as_u64) != Some(WINDOW_BOUNDS_SCHEMA_VERSION) {
        return None;
    }
    let mode = WindowMode::parse(obj.get("mode").and_then(Value::as_str)?)?;
    let read_f32 = |key: &str| {
        let v = obj.get(key)?.as_f64()?;
        let f = v as f32;
        (v.is_finite() && f.is_finite()).then_some(norm_zero(f))
    };
    let candidate = SavedWindowBounds {
        mode,
        x: read_f32("x")?,
        y: read_f32("y")?,
        width: read_f32("width")?,
        height: read_f32("height")?,
    };
    candidate
        .is_valid_for_storage()
        .then_some(SavedWindowBounds {
            width: candidate.width.clamp(MIN_WINDOW_WIDTH, MAX_WINDOW_DIM),
            height: candidate.height.clamp(MIN_WINDOW_HEIGHT, MAX_WINDOW_DIM),
            ..candidate
        })
}
/// Reads and validates saved bounds from `path` (symlink-safe and size-bounded).
pub fn load_from(path: &Path) -> Option<SavedWindowBounds> {
    let (parent, dest) = split_bounds_path(path).ok()?;
    let (file, len) = is_real_dir(parent).then(|| open_regular_readonly(&dest).ok())??;
    let mut buf = Vec::new();
    let cap = MAX_WINDOW_BOUNDS_BYTES;
    let ok =
        len <= cap && file.take(cap + 1).read_to_end(&mut buf).is_ok() && buf.len() as u64 <= cap;
    ok.then(|| parse_json_bytes(&buf)).flatten()
}
/// Loads saved bounds from [`default_path`], returning `None` under isolation.
pub fn load_default() -> Option<SavedWindowBounds> {
    default_path().and_then(|path| load_from(&path))
}
fn fallback_display_bounds() -> Bounds<Pixels> {
    Bounds::new(
        point(px(0.0), px(0.0)),
        size(px(FALLBACK_DISPLAY_WIDTH), px(FALLBACK_DISPLAY_HEIGHT)),
    )
}
fn has_positive_size(b: Bounds<Pixels>) -> bool {
    f32::from(b.size.width) > 0.0 && f32::from(b.size.height) > 0.0
}
fn usable_bounds(display: &DisplayRect) -> Bounds<Pixels> {
    if has_positive_size(display.visible) {
        display.visible
    } else if has_positive_size(display.full) {
        display.full
    } else {
        fallback_display_bounds()
    }
}
fn intersection_area(a: Bounds<Pixels>, b: Bounds<Pixels>) -> f64 {
    let inter = a.intersect(&b);
    let (w, h) = (
        f64::from(f32::from(inter.size.width)),
        f64::from(f32::from(inter.size.height)),
    );
    if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
}
fn clamp_origin(x: f32, y: f32, w: f32, h: f32, area: Bounds<Pixels>) -> (f32, f32) {
    let (left, top) = (f32::from(area.origin.x), f32::from(area.origin.y));
    let max_x = (left + f32::from(area.size.width).max(1.0) - w).max(left);
    let max_y = (top + f32::from(area.size.height).max(1.0) - h).max(top);
    (
        norm_zero(x.clamp(left, max_x)),
        norm_zero(y.clamp(top, max_y)),
    )
}
/// Applies `cascade_count * CASCADE_OFFSET` to `frame` while keeping it inside `area`.
pub fn apply_cascade(frame: Bounds<Pixels>, area: Bounds<Pixels>, count: usize) -> Bounds<Pixels> {
    if count == 0 {
        return frame;
    }
    let d = CASCADE_OFFSET * (count.min(MAX_CASCADE_STEPS) as f32);
    let (w, h) = (f32::from(frame.size.width), f32::from(frame.size.height));
    let (x, y) = clamp_origin(
        f32::from(frame.origin.x) + d,
        f32::from(frame.origin.y) + d,
        w,
        h,
        area,
    );
    Bounds::new(point(px(x), px(y)), frame.size)
}
/// Clamps `saved` onto the best matching display (or centers it on the
/// primary/first display when disconnected) and applies optional cascade offset.
pub fn resolve_saved_bounds(
    saved: SavedWindowBounds,
    displays: &[DisplayRect],
    cascade_count: usize,
) -> ResolvedWindowBounds {
    resolve_saved_bounds_with(saved, displays, cascade_count, RESTORE_FULLSCREEN_DIRECTLY)
}
pub(crate) fn resolve_saved_bounds_with(
    saved: SavedWindowBounds,
    displays: &[DisplayRect],
    cascade_count: usize,
    allow_fullscreen: bool,
) -> ResolvedWindowBounds {
    let saved_rect = saved.rect();
    let mut best: Option<(usize, f64, bool)> = None;
    for (idx, display) in displays.iter().enumerate() {
        let area = intersection_area(saved_rect, display.full);
        if area > 0.0
            && best.is_none_or(|(_, ba, bp)| area > ba || (area == ba && display.is_primary && !bp))
        {
            best = Some((idx, area, display.is_primary));
        }
    }
    let (display_index, matched, area) = match best {
        Some((idx, _, _)) => (Some(idx), true, usable_bounds(&displays[idx])),
        None if !displays.is_empty() => {
            let idx = displays.iter().position(|d| d.is_primary).unwrap_or(0);
            (Some(idx), false, usable_bounds(&displays[idx]))
        }
        None => (None, true, fallback_display_bounds()),
    };
    let (aw, ah) = (
        f32::from(area.size.width).max(1.0),
        f32::from(area.size.height).max(1.0),
    );
    let width = norm_zero(saved.width.clamp(MIN_WINDOW_WIDTH.min(aw), aw));
    let height = norm_zero(saved.height.clamp(MIN_WINDOW_HEIGHT.min(ah), ah));
    let (bx, by) = if matched {
        clamp_origin(saved.x, saved.y, width, height, area)
    } else {
        (
            norm_zero(f32::from(area.origin.x) + ((aw - width) * 0.5).max(0.0)),
            norm_zero(f32::from(area.origin.y) + ((ah - height) * 0.5).max(0.0)),
        )
    };
    let final_rect = apply_cascade(
        Bounds::new(point(px(bx), px(by)), size(px(width), px(height))),
        area,
        cascade_count,
    );
    let restored = SavedWindowBounds {
        mode: if cascade_count > 0 {
            WindowMode::Windowed
        } else {
            saved.mode
        },
        x: norm_zero(f32::from(final_rect.origin.x)),
        y: norm_zero(f32::from(final_rect.origin.y)),
        width: norm_zero(f32::from(final_rect.size.width)),
        height: norm_zero(f32::from(final_rect.size.height)),
    };
    ResolvedWindowBounds {
        window_bounds: restored.to_window_bounds(allow_fullscreen),
        display_index,
        restored,
    }
}

static IO_LOCK: Mutex<()> = Mutex::new(());
static LAST_SAVED: Mutex<Option<(PathBuf, SavedWindowBounds)>> = Mutex::new(None);
static SAVER: OnceLock<Option<CoalescedBoundsSaver>> = OnceLock::new();
fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
fn wait_cv<'a>(
    cv: &Condvar,
    st: MutexGuard<'a, SaverState>,
    d: Duration,
) -> MutexGuard<'a, SaverState> {
    cv.wait_timeout(st, d)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}
#[derive(Default)]
struct SaverState {
    pending: Option<(PathBuf, SavedWindowBounds, Instant)>,
    last: Option<(PathBuf, SavedWindowBounds)>,
    epoch: u64,
    flush: usize,
    writing: bool,
    #[cfg(test)]
    stopped: bool,
}
pub(crate) struct CoalescedBoundsSaver {
    shared: Arc<(Mutex<SaverState>, Condvar)>,
    delay: Duration,
    #[cfg(test)]
    handle: Option<std::thread::JoinHandle<()>>,
}
impl CoalescedBoundsSaver {
    pub(crate) fn spawn<F: Fn(&Path, SavedWindowBounds) -> io::Result<()> + Send + 'static>(
        delay: Duration,
        last: Option<(PathBuf, SavedWindowBounds)>,
        write: F,
    ) -> io::Result<Self> {
        let state = SaverState {
            last,
            ..SaverState::default()
        };
        let shared = Arc::new((Mutex::new(state), Condvar::new()));
        let bg = Arc::clone(&shared);
        let h = std::thread::Builder::new()
            .name("wings-bounds-save".into())
            .spawn(move || saver_loop(&bg, write))?;
        let _ = &h;
        Ok(Self {
            shared,
            delay,
            #[cfg(test)]
            handle: Some(h),
        })
    }
    pub(crate) fn enqueue(&self, path: PathBuf, bounds: SavedWindowBounds) {
        let mut st = lock_unpoison(&self.shared.0);
        let eq = |p: &PathBuf, b: SavedWindowBounds| *p == path && b == bounds;
        if st.pending.as_ref().is_some_and(|(p, b, _)| eq(p, *b)) {
            return;
        }
        if !st.writing && st.last.as_ref().is_some_and(|(p, b)| eq(p, *b)) {
            st.pending = None;
            return;
        }
        st.pending = Some((path, bounds, Instant::now() + self.delay));
        self.shared.1.notify_all();
    }
    fn seed_last(&self, path: PathBuf, bounds: SavedWindowBounds) {
        let mut st = lock_unpoison(&self.shared.0);
        if st.pending.is_none() && !st.writing {
            st.last = Some((path, bounds));
        }
    }
    fn invalidate_last(&self) {
        let mut st = lock_unpoison(&self.shared.0);
        st.epoch = st.epoch.wrapping_add(1);
        st.last = None;
    }
    pub(crate) fn wait(&self, timeout: Duration, flush: bool) -> bool {
        let (mut st, deadline) = (lock_unpoison(&self.shared.0), Instant::now() + timeout);
        if st.pending.is_none() && !st.writing {
            return true;
        }
        if flush {
            st.flush += 1;
            if st.pending.is_some() {
                self.shared.1.notify_all();
            }
        }
        while st.pending.is_some() || st.writing {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            st = wait_cv(&self.shared.1, st, rem);
        }
        if flush {
            st.flush -= 1;
        }
        st.pending.is_none() && !st.writing
    }
}
#[cfg(test)]
impl Drop for CoalescedBoundsSaver {
    fn drop(&mut self) {
        lock_unpoison(&self.shared.0).stopped = true;
        self.shared.1.notify_all();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
fn is_stopped(st: &SaverState) -> bool {
    #[cfg(test)]
    return st.stopped;
    #[cfg(not(test))]
    {
        let _ = st;
        false
    }
}
fn saver_loop(
    shared: &(Mutex<SaverState>, Condvar),
    write: impl Fn(&Path, SavedWindowBounds) -> io::Result<()>,
) {
    let (mut st, cv) = (lock_unpoison(&shared.0), &shared.1);
    loop {
        while st.pending.is_none() {
            if is_stopped(&st) {
                return;
            }
            st = cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        let Some(dl) = st.pending.as_ref().map(|t| t.2) else {
            continue;
        };
        let now = Instant::now();
        if st.flush == 0 && !is_stopped(&st) && dl > now {
            st = wait_cv(cv, st, dl.saturating_duration_since(now));
            continue;
        }
        let Some((path, bounds, _)) = st.pending.take() else {
            continue;
        };
        let epoch = st.epoch;
        st.writing = true;
        drop(st);
        let res = write(&path, bounds);
        st = lock_unpoison(&shared.0);
        st.writing = false;
        match res {
            Ok(()) if st.epoch == epoch => st.last = Some((path, bounds)),
            Ok(()) => {}
            Err(e) => eprintln!("hermes-wings: failed to save window bounds: {e}"),
        }
        cv.notify_all();
    }
}
fn save_to_locked(path: &Path, bounds: SavedWindowBounds) -> io::Result<()> {
    let _guard = lock_unpoison(&IO_LOCK);
    let body = serialize_json(bounds)?;
    let (parent, dest) = split_bounds_path(path)?;
    ensure_private_dir(parent).map_err(invalid_input)?;
    let res = atomic_write_0600(&dest, &body);
    if res.is_ok() {
        *lock_unpoison(&LAST_SAVED) = Some((path.to_path_buf(), bounds));
    }
    res
}
/// Atomically writes `bounds` to `path` via a sibling temp file (`0600` on Unix).
pub fn save_to(path: &Path, bounds: SavedWindowBounds) -> io::Result<()> {
    flush_pending_saves();
    if let Some(Some(saver)) = SAVER.get() {
        saver.invalidate_last();
    }
    save_to_locked(path, bounds)
}
fn matches_last(path: &Path, bounds: SavedWindowBounds) -> bool {
    lock_unpoison(&LAST_SAVED)
        .as_ref()
        .is_some_and(|(p, b)| p == path && *b == bounds)
}
fn seed_last(path: &Path, bounds: SavedWindowBounds) {
    *lock_unpoison(&LAST_SAVED) = Some((path.to_path_buf(), bounds));
    if let Some(Some(saver)) = SAVER.get() {
        saver.seed_last(path.to_path_buf(), bounds);
    }
}
fn schedule_save(path: PathBuf, bounds: SavedWindowBounds) {
    if SAVER.get().is_none() && matches_last(&path, bounds) {
        return;
    }
    let init = lock_unpoison(&LAST_SAVED).clone();
    match SAVER
        .get_or_init(|| CoalescedBoundsSaver::spawn(SAVE_DEBOUNCE, init, save_to_locked).ok())
    {
        Some(saver) => saver.enqueue(path, bounds),
        None => {
            let _ = save_to_locked(&path, bounds);
        }
    }
}
fn flush_snapshot(path: &Path, bounds: SavedWindowBounds) {
    if let Some(Some(saver)) = SAVER.get() {
        saver.enqueue(path.to_path_buf(), bounds);
        let _ = saver.wait(SAVE_FLUSH_TIMEOUT, true);
    } else if !matches_last(path, bounds) {
        let _ = save_to_locked(path, bounds);
    }
}
/// Flushes any pending debounced window-bounds save (no-op when idle).
pub fn flush_pending_saves() {
    if let Some(Some(saver)) = SAVER.get() {
        let _ = saver.wait(SAVE_FLUSH_TIMEOUT, true);
    }
}
pub(crate) use crate::window_place::place;
pub(crate) fn options_for_main(
    cx: &App,
    runtime_options: &RuntimeOptions,
    effective_size: Option<(u32, u32)>,
) -> (WindowOptions, Option<SavedWindowBounds>) {
    let mut options = window_options_for_size(cx, effective_size);
    let existing = cx
        .windows()
        .into_iter()
        .filter(|w| w.downcast::<WingsWorkspace>().is_some())
        .count();
    if persistence_enabled_for(runtime_options)
        && let Some(loaded) = load_default()
    {
        place(&mut options, loaded, existing, cx);
        return (options, Some(loaded));
    }
    if existing > 0
        && let Some(WindowBounds::Windowed(frame)) = options.window_bounds
    {
        let area = cx
            .primary_display()
            .map(|d| d.visible_bounds())
            .filter(|b| has_positive_size(*b))
            .unwrap_or_else(fallback_display_bounds);
        options.window_bounds = Some(WindowBounds::Windowed(apply_cascade(frame, area, existing)));
    }
    (options, None)
}
pub(crate) fn attach(
    ws: &mut WingsWorkspace,
    loaded: Option<SavedWindowBounds>,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    let path = persistence_enabled_for(&ws.options)
        .then(default_path)
        .flatten();
    if let Some(ref path) = path {
        if let Some(saved) = loaded {
            seed_last(path, saved);
        }
        let skip_initial = Rc::new(Cell::new(None::<SavedWindowBounds>));
        let skip_on_settle = Rc::clone(&skip_initial);
        let had_loaded = loaded.is_some();
        cx.defer_in(window, move |ws, window, _| {
            if !had_loaded {
                skip_on_settle.set(SavedWindowBounds::from_valid_window_bounds(
                    window.window_bounds(),
                ));
            }
            ws.window_bounds_settled = true;
        });
        let observe_path = path.clone();
        let sub = cx.observe_window_bounds(window, move |ws, window, _| {
            if !ws.window_bounds_settled || is_isolated() {
                return;
            }
            let Some(b) = SavedWindowBounds::from_valid_window_bounds(window.window_bounds())
            else {
                return;
            };
            if skip_initial.get() == Some(b) {
                return;
            }
            skip_initial.set(None);
            schedule_save(observe_path.clone(), b);
        });
        ws._subscriptions.push(sub);
    }
    window.on_window_should_close(cx, move |window, cx| {
        if !crate::bootstrap::quit_guard_glue::should_close_window(window, cx) {
            return false;
        }
        if let Some(ref path) = path {
            flush_window_to(path, window, cx);
        } else {
            flush_window(window, cx);
        }
        crate::window_tabs::window_closing(window, cx);
        true
    });
}
fn flush_window_to(path: &Path, window: &Window, cx: &App) {
    if is_isolated() {
        return;
    }
    let capture = window.root::<WingsWorkspace>().flatten().is_some_and(|e| {
        let ws = e.read(cx);
        ws.window_bounds_settled && persistence_enabled_for(&ws.options)
    });
    if capture
        && let Some(bounds) = SavedWindowBounds::from_valid_window_bounds(window.window_bounds())
    {
        flush_snapshot(path, bounds);
    } else {
        flush_pending_saves();
    }
}
/// Captures and immediately flushes `window`'s bounds when it is a settled,
/// persisted [`WingsWorkspace`], otherwise flushes any pending debounced save.
pub fn flush_window(window: &Window, cx: &App) {
    if let Some(path) = default_path() {
        flush_window_to(&path, window, cx);
    }
}
pub(crate) fn close_window(window: &mut Window, cx: &mut App) {
    if !crate::bootstrap::quit_guard_glue::should_close_window(window, cx) {
        return;
    }
    flush_window(window, cx);
    crate::window_tabs::window_closing(window, cx);
    window.remove_window();
}
fn read_handle_bounds(
    handle: WindowHandle<WingsWorkspace>,
    cx: &mut App,
) -> Result<Option<WindowBounds>, ()> {
    handle
        .update(cx, |ws, window, _| {
            (ws.window_bounds_settled && persistence_enabled_for(&ws.options))
                .then(|| window.window_bounds())
        })
        .map_err(|_| ())
}
/// Captures the active (or most recent) settled persisted [`WingsWorkspace`]
/// window's bounds and flushes them synchronously before application exit.
pub fn capture_and_flush_all(cx: &mut App) {
    let Some(path) = default_path() else {
        return;
    };
    if let Some(active) = cx
        .active_window()
        .and_then(|h| h.downcast::<WingsWorkspace>())
    {
        match read_handle_bounds(active, cx) {
            Ok(Some(wb)) => {
                if let Some(bounds) = SavedWindowBounds::from_valid_window_bounds(wb) {
                    flush_snapshot(&path, bounds);
                } else {
                    flush_pending_saves();
                }
                return;
            }
            Err(()) => {
                flush_pending_saves();
                return;
            }
            Ok(None) => {}
        }
    }
    let handles: Vec<_> = cx
        .windows()
        .into_iter()
        .rev()
        .filter_map(|h| h.downcast::<WingsWorkspace>())
        .collect();
    for handle in handles {
        if let Ok(Some(wb)) = read_handle_bounds(handle, cx)
            && let Some(bounds) = SavedWindowBounds::from_valid_window_bounds(wb)
        {
            flush_snapshot(&path, bounds);
            return;
        }
    }
    flush_pending_saves();
}
#[cfg(test)]
#[path = "window_bounds_tests.rs"]
mod tests;
