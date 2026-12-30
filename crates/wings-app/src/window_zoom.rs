//! Persistent window UI zoom (`wings-window-zoom.json`) backed by GPUI `0.3.0`'s
//! [`Window::set_rem_size`] and secondary-webview `host.fontConfig` forwarding.
//!
//! Uses Hermes Desktop's exponential zoom-level model (`ZOOM_FACTOR_BASE = 1.2`,
//! level clamped to `-9.0..=9.0`, step `0.1`, `factor = 1.2^level`, rounded
//! percent `19%..=516%`, first step up `102%`). Stored beside
//! `wings-window-bounds.json` under `wings_platform::app_log::config_dir()` using
//! atomic `0600` writes and symlink-safe, size-bounded reads. Bypassed under
//! test/isolation guards, `--state`, and `--check-startup`.
//!
//! # What scales
//! Native views read the factor through [`wings_ui::scale`]; `Window::set_rem_size` covers the
//! few lengths GPUI's own helpers give in rems. Window bounds and OS window controls do not scale.
//! Mounted secondary webviews receive `PortalBridgeToWeb::FontConfig { ui_scale_percent }`
//! immediately, and newly mounted or reloaded secondary webviews are seeded via
//! `seed_webview`.

use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use gpui::{App, BorrowAppContext, Global, Pixels, Window, px};
use serde_json::{Map, Value, json};
use wings_webview::WebViewHost;
use wings_webview::bridge::{FontConfig, PortalBridgeToWeb};

use crate::RuntimeOptions;
use crate::globals::{WebViewHostGlobal, WingsAppGlobals};
use crate::upstream::bridge_ops::themes::{
    atomic_write_0600, ensure_private_dir, is_real_dir, open_regular_readonly,
};
use crate::window_bounds::{is_isolated, split_bounds_path};
use crate::workspace::WingsWorkspace;

/// File name persisted inside `wings_platform::app_log::config_dir()`.
pub const WINDOW_ZOOM_FILE_NAME: &str = "wings-window-zoom.json";
/// Current on-disk schema version (stores exponential `zoom_level`).
pub const WINDOW_ZOOM_SCHEMA_VERSION: u64 = 2;
const LEGACY_WINDOW_ZOOM_SCHEMA_VERSION: u64 = 1;
/// Maximum accepted file size for `wings-window-zoom.json` in bytes.
pub const MAX_WINDOW_ZOOM_BYTES: u64 = 1024;
/// Base GPUI root em size in logical pixels (`16.0px` in GPUI `0.3.0`).
pub const BASE_REM_SIZE_PX: f32 = 16.0;
/// Exponential zoom base matching Hermes Desktop `zoom.ts` (`factor = 1.2^level`).
pub const ZOOM_FACTOR_BASE: f32 = 1.2;
/// Minimum allowed exponential zoom level (`1.2^-9` ≈ `19%`).
pub const MIN_ZOOM_LEVEL: f32 = -9.0;
/// Maximum allowed exponential zoom level (`1.2^9` ≈ `516%`).
pub const MAX_ZOOM_LEVEL: f32 = 9.0;
/// Default exponential zoom level (`1.2^0` = `100%`).
pub const DEFAULT_ZOOM_LEVEL: f32 = 0.0;
/// Level step increment per zoom-in / zoom-out action (`0.1` -> `102%` on first step).
pub const ZOOM_STEP: f32 = 0.1;
/// Minimum allowed zoom multiplier (`1.2^-9` ≈ `0.1938067`, `19%`).
pub const MIN_ZOOM_FACTOR: f32 = 0.193_806_7;
/// Maximum allowed zoom multiplier (`1.2^9` ≈ `5.1597805`, `516%`).
pub const MAX_ZOOM_FACTOR: f32 = 5.159_780_5;
/// Default zoom multiplier (`100%`).
pub const DEFAULT_ZOOM_FACTOR: f32 = 1.0;

const ZOOM_FACTOR_BASE_F64: f64 = 1.2;

#[derive(Clone, Debug)]
struct WindowZoomGlobal {
    level: f32,
    disk_bytes: Option<Vec<u8>>,
}

impl Global for WindowZoomGlobal {}

/// Clamps an exponential zoom `level` to `MIN_ZOOM_LEVEL..=MAX_ZOOM_LEVEL`,
/// returning [`DEFAULT_ZOOM_LEVEL`] for non-finite inputs.
pub fn clamp_zoom_level(level: f32) -> f32 {
    if !level.is_finite() {
        return DEFAULT_ZOOM_LEVEL;
    }
    let clamped = level.clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL);
    if clamped == 0.0 { 0.0 } else { clamped }
}

/// Steps `current_level` by `delta_steps * ZOOM_STEP`, snapped to tenths and clamped.
pub fn step_zoom_level(current_level: f32, delta_steps: i32) -> f32 {
    let base = f64::from(clamp_zoom_level(current_level));
    let next = base + 0.1_f64 * f64::from(delta_steps);
    let rounded = (next * 10.0).round() / 10.0;
    clamp_zoom_level(rounded as f32)
}

/// Converts an exponential zoom `level` into its clamped multiplier (`1.2^level`).
pub fn zoom_level_to_factor(level: f32) -> f32 {
    let clamped = f64::from(clamp_zoom_level(level));
    ZOOM_FACTOR_BASE_F64.powf(clamped) as f32
}

/// Converts a zoom multiplier into a clamped exponential zoom level (`log_1.2(factor)`).
pub fn factor_to_zoom_level(factor: f32) -> f32 {
    if !factor.is_finite() {
        return DEFAULT_ZOOM_LEVEL;
    }
    if factor <= 0.0 {
        return MIN_ZOOM_LEVEL;
    }
    clamp_zoom_level((f64::from(factor).ln() / ZOOM_FACTOR_BASE_F64.ln()) as f32)
}

/// Converts an exponential zoom `level` into a rounded integer percentage (`19..=516`).
pub fn level_to_percent(level: f32) -> u32 {
    let clamped = f64::from(clamp_zoom_level(level));
    (ZOOM_FACTOR_BASE_F64.powf(clamped) * 100.0).round() as u32
}

/// Converts an integer percentage into a clamped exponential zoom level.
pub fn percent_to_level(percent: u32) -> f32 {
    if percent == 0 {
        MIN_ZOOM_LEVEL
    } else {
        factor_to_zoom_level(percent as f32 / 100.0)
    }
}

/// Clamps `factor` to `MIN_ZOOM_FACTOR..=MAX_ZOOM_FACTOR` via the exponential
/// zoom-level range, returning [`DEFAULT_ZOOM_FACTOR`] for non-finite inputs.
pub fn clamp_zoom(factor: f32) -> f32 {
    if !factor.is_finite() {
        return DEFAULT_ZOOM_FACTOR;
    }
    zoom_level_to_factor(factor_to_zoom_level(factor))
}

/// Steps a zoom multiplier `current` by `delta_steps * ZOOM_STEP` in zoom-level space.
pub fn step_zoom(current: f32, delta_steps: i32) -> f32 {
    zoom_level_to_factor(step_zoom_level(factor_to_zoom_level(current), delta_steps))
}

/// Converts a zoom factor into an integer percentage (`19..=516`).
pub fn zoom_percent(factor: f32) -> u32 {
    level_to_percent(factor_to_zoom_level(factor))
}

/// Computes the GPUI `rem_size` (`16.0 * factor`) corresponding to `factor`.
///
/// Note: GPUI `0.3.0` applies `rem_size` only to `rems(...)` lengths, not `px(...)`.
pub fn rem_size_for(factor: f32) -> Pixels {
    px(BASE_REM_SIZE_PX * clamp_zoom(factor))
}

/// Returns `true` when reading and writing `wings-window-zoom.json` is allowed.
pub fn persistence_enabled_for(options: &RuntimeOptions) -> bool {
    persistence_enabled_with(options, is_isolated())
}

pub(crate) fn persistence_enabled_with(options: &RuntimeOptions, isolated: bool) -> bool {
    !isolated && options.state_preset.is_none() && !options.headless_smoke
}

/// Default `wings-window-zoom.json` path, or `None` under isolation guards.
pub fn default_path() -> Option<PathBuf> {
    (!is_isolated())
        .then(wings_platform::app_log::config_dir)
        .flatten()
        .map(|dir| dir.join(WINDOW_ZOOM_FILE_NAME))
}

/// Serializes an exponential zoom `level` into the version-2 JSON payload.
pub fn serialize_level_json(level: f32) -> io::Result<Vec<u8>> {
    if !level.is_finite() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "zoom level not finite",
        ));
    }
    let clamped = f64::from(clamp_zoom_level(level));
    let rounded = (clamped * 1_000_000.0).round() / 1_000_000.0;
    let clean = if rounded == 0.0 { 0.0 } else { rounded };
    let payload = json!({
        "version": WINDOW_ZOOM_SCHEMA_VERSION,
        "zoom_level": clean,
    });
    let body = serde_json::to_vec_pretty(&payload)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    if body.len() as u64 > MAX_WINDOW_ZOOM_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "too large"));
    }
    Ok(body)
}

/// Serializes a zoom `factor` into the version-2 JSON payload.
pub fn serialize_json(factor: f32) -> io::Result<Vec<u8>> {
    if !factor.is_finite() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "zoom factor not finite",
        ));
    }
    serialize_level_json(factor_to_zoom_level(factor))
}

/// Parses and validates a version-2 (`zoom_level`) or legacy version-1
/// (`zoom_factor`) `wings-window-zoom.json` payload, returning a clamped level.
pub fn parse_json_level(bytes: &[u8]) -> Option<f32> {
    if bytes.len() as u64 > MAX_WINDOW_ZOOM_BYTES {
        return None;
    }
    let obj: Map<String, Value> = serde_json::from_slice(bytes).ok()?;
    match obj.get("version").and_then(Value::as_u64)? {
        WINDOW_ZOOM_SCHEMA_VERSION => {
            let raw = obj.get("zoom_level")?.as_f64()?;
            let level = raw as f32;
            (raw.is_finite() && level.is_finite()).then(|| clamp_zoom_level(level))
        }
        LEGACY_WINDOW_ZOOM_SCHEMA_VERSION => {
            let raw = obj.get("zoom_factor")?.as_f64()?;
            let factor = raw as f32;
            (raw.is_finite() && factor.is_finite() && factor > 0.0)
                .then(|| factor_to_zoom_level(factor))
        }
        _ => None,
    }
}

/// Parses and validates a version-2 or legacy version-1 payload into a zoom factor.
pub fn parse_json_bytes(bytes: &[u8]) -> Option<f32> {
    parse_json_level(bytes).map(zoom_level_to_factor)
}

fn read_bytes_from(path: &Path) -> Option<Vec<u8>> {
    let (parent, dest) = split_bounds_path(path).ok()?;
    let (file, len) = is_real_dir(parent).then(|| open_regular_readonly(&dest).ok())??;
    let mut buf = Vec::new();
    let cap = MAX_WINDOW_ZOOM_BYTES;
    let ok =
        len <= cap && file.take(cap + 1).read_to_end(&mut buf).is_ok() && buf.len() as u64 <= cap;
    ok.then_some(buf)
}

fn read_level_from(path: &Path) -> Option<f32> {
    read_bytes_from(path).as_deref().and_then(parse_json_level)
}

/// Reads and validates the persisted zoom factor from `path` (symlink-safe and size-bounded).
pub fn load_from(path: &Path) -> Option<f32> {
    read_level_from(path).map(zoom_level_to_factor)
}

/// Loads the persisted zoom factor from [`default_path`], returning `None` under isolation.
pub fn load_default() -> Option<f32> {
    default_path().and_then(|path| load_from(&path))
}

fn write_level_to(path: &Path, level: f32) -> io::Result<Vec<u8>> {
    let body = serialize_level_json(level)?;
    let (parent, dest) = split_bounds_path(path)?;
    ensure_private_dir(parent).map_err(|msg| io::Error::new(ErrorKind::InvalidInput, msg))?;
    atomic_write_0600(&dest, &body)?;
    Ok(body)
}

/// Atomically writes `factor` to `path` via a sibling temp file (`0600` on Unix).
pub fn save_to(path: &Path, factor: f32) -> io::Result<()> {
    if !factor.is_finite() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "zoom factor not finite",
        ));
    }
    write_level_to(path, factor_to_zoom_level(factor)).map(|_| ())
}

/// Returns the active session exponential zoom level without touching disk.
pub fn current_level(cx: &App) -> f32 {
    cx.try_global::<WindowZoomGlobal>()
        .map_or(DEFAULT_ZOOM_LEVEL, |g| g.level)
}

/// Returns the active session zoom factor without touching disk.
pub fn current_factor(cx: &App) -> f32 {
    zoom_level_to_factor(current_level(cx))
}

fn runtime_options(cx: &App) -> RuntimeOptions {
    cx.try_global::<WingsAppGlobals>()
        .map(|g| g.options.clone())
        .unwrap_or_default()
}

/// Resolves and caches the startup zoom level without touching disk if already loaded.
pub(crate) fn load_factor(cx: &mut App) -> f32 {
    let options = runtime_options(cx);
    let level = if options.state_preset.is_some() {
        DEFAULT_ZOOM_LEVEL
    } else if let Some(existing) = cx.try_global::<WindowZoomGlobal>() {
        existing.level
    } else {
        let disk_bytes = persistence_enabled_for(&options)
            .then(default_path)
            .flatten()
            .and_then(|path| read_bytes_from(&path));
        let loaded = disk_bytes
            .as_deref()
            .and_then(parse_json_level)
            .unwrap_or(DEFAULT_ZOOM_LEVEL);
        cx.set_global(WindowZoomGlobal {
            level: loaded,
            disk_bytes,
        });
        loaded
    };
    zoom_level_to_factor(level)
}

/// Returns the active zoom factor, reloading `wings-window-zoom.json` if it changed on disk.
pub(crate) fn refresh_factor(cx: &mut App) -> f32 {
    let options = runtime_options(cx);
    if options.state_preset.is_some() {
        return DEFAULT_ZOOM_FACTOR;
    }
    let persist = persistence_enabled_for(&options);
    let path = persist.then(default_path).flatten();
    refresh_factor_from(path.as_deref(), persist, cx)
}

fn refresh_factor_from(path: Option<&Path>, persist: bool, cx: &mut App) -> f32 {
    if !cx.has_global::<WindowZoomGlobal>() {
        let disk_bytes = persist.then_some(path).flatten().and_then(read_bytes_from);
        let level = disk_bytes
            .as_deref()
            .and_then(parse_json_level)
            .unwrap_or(DEFAULT_ZOOM_LEVEL);
        cx.set_global(WindowZoomGlobal { level, disk_bytes });
        return zoom_level_to_factor(level);
    }
    if persist && let Some(path) = path {
        let current_bytes = read_bytes_from(path);
        let changed = cx
            .try_global::<WindowZoomGlobal>()
            .is_some_and(|g| g.disk_bytes != current_bytes);
        if changed {
            let level = current_bytes
                .as_deref()
                .and_then(parse_json_level)
                .unwrap_or(DEFAULT_ZOOM_LEVEL);
            cx.set_global(WindowZoomGlobal {
                level,
                disk_bytes: current_bytes,
            });
            let factor = zoom_level_to_factor(level);
            apply_to_all_windows(level, true, cx);
            return factor;
        }
    }
    current_factor(cx)
}

/// Resolves and applies the initial zoom level when opening a new window.
pub(crate) fn apply_startup(options: &RuntimeOptions, window: &mut Window, cx: &mut App) {
    let level = if options.state_preset.is_some() {
        DEFAULT_ZOOM_LEVEL
    } else {
        factor_to_zoom_level(load_factor(cx))
    };
    wings_ui::scale::set_interface_scale(zoom_level_to_factor(level));
    window.set_rem_size(rem_size_for(zoom_level_to_factor(level)));
    if level != DEFAULT_ZOOM_LEVEL {
        forward_to_secondary_webview(level, cx);
    }
}

fn post_font_config(host: &mut WebViewHost, ui_scale_percent: u32) {
    host.post_bridge_message(PortalBridgeToWeb::FontConfig(FontConfig {
        chosen_family: wings_ui::faces::chosen().map(|name| format!("'{name}'")),
        chat_text_scale: f64::from(wings_ui::scale::chat_text_percent()) / 100.0,
        ui_scale_percent,
    }));
}

/// Seeds a newly mounted or reloaded secondary [`WebViewHost`] with the saved
/// session zoom factor so lazy Settings and portal mounts inherit it.
pub(crate) fn seed_webview(host: &mut WebViewHost, cx: &App) {
    if !host.is_mounted() {
        return;
    }
    let level = current_level(cx);
    if (level - DEFAULT_ZOOM_LEVEL).abs() <= f32::EPSILON {
        return;
    }
    post_font_config(host, level_to_percent(level));
}

fn forward_to_secondary_webview(level: f32, cx: &mut App) {
    if !cx.has_global::<WebViewHostGlobal>() {
        return;
    }
    let ui_scale_percent = level_to_percent(level);
    cx.update_global::<WebViewHostGlobal, _>(|global, _| {
        global.for_each_mounted(|host| post_font_config(host, ui_scale_percent));
    });
}

fn apply_to_all_windows(level: f32, force: bool, cx: &mut App) {
    let factor = zoom_level_to_factor(level);
    crate::text_prefs::change(cx, move |cx| {
        for window in cx.windows() {
            if let Some(handle) = window.downcast::<WingsWorkspace>() {
                // A window that closed in the meantime has nothing to scale.
                let _ = handle.update(cx, |ws, window, _| {
                    window.set_rem_size(rem_size_for(factor));
                    crate::inline_preview_glue::sync_zoom(ws, level_to_percent(level));
                });
            }
        }
        let changed = wings_ui::scale::set_interface_scale(factor);
        crate::self_update::sync_zoom(factor, cx);
        changed || force
    });
    forward_to_secondary_webview(level, cx);
}

fn set_zoom_level(target: f32, cx: &mut App) {
    let next = clamp_zoom_level(target);
    let prev = current_level(cx);
    let mut disk_bytes = cx
        .try_global::<WindowZoomGlobal>()
        .and_then(|g| g.disk_bytes.clone());
    let options = runtime_options(cx);
    if (next - prev).abs() > f32::EPSILON
        && persistence_enabled_for(&options)
        && let Some(path) = default_path()
    {
        match write_level_to(&path, next) {
            Ok(written) => disk_bytes = Some(written),
            Err(err) => eprintln!("hermes-wings: failed to save window zoom: {err}"),
        }
    }
    cx.set_global(WindowZoomGlobal {
        level: next,
        disk_bytes,
    });
    apply_to_all_windows(next, false, cx);
}

/// Updates the app-wide zoom factor, refreshes open workspace windows, forwards
/// to any mounted secondary webview, and persists when allowed.
#[cfg(test)]
pub(crate) fn set_zoom(target: f32, cx: &mut App) {
    set_zoom_level(factor_to_zoom_level(target), cx);
}

/// Sets the interface size picked in Settings, a percentage.
pub(crate) fn set_percent(percent: f64, cx: &mut App) {
    if percent.is_finite() && percent > 0.0 {
        set_zoom_level(factor_to_zoom_level((percent / 100.0) as f32), cx);
    }
}

/// Increases window zoom by one [`ZOOM_STEP`] (`0.1` level).
pub(crate) fn zoom_in(cx: &mut App) {
    set_zoom_level(step_zoom_level(current_level(cx), 1), cx);
}

/// Decreases window zoom by one [`ZOOM_STEP`] (`0.1` level).
pub(crate) fn zoom_out(cx: &mut App) {
    set_zoom_level(step_zoom_level(current_level(cx), -1), cx);
}

/// Resets window zoom to [`DEFAULT_ZOOM_LEVEL`] (`0.0`, `100%`).
pub(crate) fn zoom_reset(cx: &mut App) {
    set_zoom_level(DEFAULT_ZOOM_LEVEL, cx);
}

#[cfg(test)]
#[path = "window_zoom_tests.rs"]
mod tests;
