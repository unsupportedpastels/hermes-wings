//! Offline headless GPUI 0.3 screenshot renderer for Wings workspace states.
//!
//! Uses `gpui::HeadlessAppContext`, `gpui_renderer_wgpu::WgpuHeadlessRenderer`,
//! and `gpui_renderer_wgpu::CosmicTextSystem` with bundled TTF/OTF fonts and
//! `wings_ui::WingsAssets` SVGs. Requires no display server (no Xvfb/Wayland).

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{self, Cursor},
    iter::Peekable,
    path::{Component, Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Instant,
};

mod fs_io;
use fs_io::{open_regular_nofollow, read_json_file_bounded, write_file_atomic_nofollow};

use anyhow::{Context, Result, bail};
use gpui::{AppContext, AssetSource, HeadlessAppContext, PlatformTextSystem, px, size};
use gpui_renderer_wgpu::{CosmicTextSystem, WgpuHeadlessRenderer};
use image::{ImageFormat, RgbaImage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wings_app::fixture_loader::preset_viewport;
use wings_app::fonts::{attach_fonts_to_assets, scan_font_assets};
use wings_app::{
    ConnectionMode, DEFAULT_SKIN, RuntimeOptions, STATE_PRESET_IDS, WingsWorkspace, parse_skin,
    register_globals,
};
use wings_shell::narrow::Side;
use wings_ui::artwork::Artwork;
use wings_ui::{Backdrop, Glass, GlassScope, ThemeMode, WindowLook, WingsAssets};

const DEFAULT_WIDTH: u32 = 1440;
const DEFAULT_HEIGHT: u32 = 900;
const MIN_DIM: u32 = 64;
const MAX_DIM: u32 = 16_384;
const SETTLE_FRAMES: usize = 2;
const DEFAULT_STATES_JSON: &str = "fixtures/states.json";
const DEFAULT_FONTS_DIR: &str = "crates/wings-icons/assets/fonts";
const FALLBACK_FONT_FAMILY: &str = "Wings Sans";
const MAX_JSON_BYTES: u64 = 64 * 1024 * 1024;

enum RefDir {
    Auto,
    None,
    Path(PathBuf),
}

struct CliConfig {
    fixture: PathBuf,
    out: PathBuf,
    states: String,
    states_json: PathBuf,
    ref_dir: RefDir,
    collapsed_rail: bool,
    side_sheet: bool,
    skin: &'static str,
    backdrop: Backdrop,
    width: Option<u32>,
    height: Option<u32>,
    scale: f32,
    fonts_dir: PathBuf,
}

type ClipRect = (u32, u32, u32, u32);
type StateSpec = (u32, u32, ThemeMode, Option<ClipRect>);

fn usage() -> &'static str {
    "Usage: wings-render-states --fixture JSON --out DIR [--states CSV|all] [--states-json PATH] [--ref-dir PATH|none] [--collapsed-rail] [--side-sheet] [--skin NAME] [--artwork NAME] [--glass sidebar|window] [--width N] [--height N] [--scale F] [--fonts-dir PATH]"
}

fn next_value<'a>(
    flag: &str,
    inline: Option<&'a str>,
    iter: &mut Peekable<std::slice::Iter<'a, String>>,
) -> Result<&'a str> {
    if let Some(val) = inline {
        if val.is_empty() {
            bail!("{flag} requires a non-empty value");
        }
        return Ok(val);
    }
    iter.next()
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .with_context(|| format!("{flag} requires a value"))
}

fn collect_utf8_args(raw: impl IntoIterator<Item = OsString>) -> Result<Vec<String>> {
    raw.into_iter()
        .enumerate()
        .map(|(idx, arg)| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("argument {idx} contains invalid UTF-8"))
        })
        .collect()
}

fn validate_dim(label: &str, val: u32) -> Result<u32> {
    if !(MIN_DIM..=MAX_DIM).contains(&val) {
        bail!("{label} must be in {MIN_DIM}..={MAX_DIM}, got {val}");
    }
    Ok(val)
}

fn parse_dim(flag: &str, raw: &str) -> Result<u32> {
    let val: u32 = raw
        .trim()
        .parse()
        .with_context(|| format!("invalid {flag} '{raw}'"))?;
    validate_dim(flag, val)
}

fn parse_cli(args: &[String]) -> Result<Option<CliConfig>> {
    let (mut fixture, mut out) = (None, None);
    let mut states = "all".to_owned();
    let mut states_json = PathBuf::from(DEFAULT_STATES_JSON);
    let mut ref_dir = RefDir::Auto;
    let (mut collapsed_rail, mut side_sheet) = (false, false);
    let mut skin: &'static str = DEFAULT_SKIN;
    let mut backdrop = Backdrop::NONE;
    let (mut width, mut height, mut scale) = (None, None, 1.0_f32);
    let mut fonts_dir = PathBuf::from(DEFAULT_FONTS_DIR);

    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        match flag {
            "-h" | "--help" => return Ok(None),
            "--fixture" => fixture = Some(PathBuf::from(next_value(flag, inline, &mut iter)?)),
            "--out" => out = Some(PathBuf::from(next_value(flag, inline, &mut iter)?)),
            "--states" => states = next_value(flag, inline, &mut iter)?.to_owned(),
            "--states-json" => states_json = PathBuf::from(next_value(flag, inline, &mut iter)?),
            "--ref-dir" => {
                let raw = next_value(flag, inline, &mut iter)?;
                ref_dir = if raw.eq_ignore_ascii_case("none") {
                    RefDir::None
                } else {
                    RefDir::Path(PathBuf::from(raw))
                };
            }
            "--collapsed-rail" => {
                anyhow::ensure!(inline.is_none(), "--collapsed-rail does not take a value");
                collapsed_rail = true;
            }
            "--side-sheet" => side_sheet = true,
            "--artwork" => {
                let raw = next_value(flag, inline, &mut iter)?;
                let art =
                    Artwork::parse(raw).with_context(|| format!("unknown artwork '{raw}'"))?;
                backdrop.artwork = Some(art);
            }
            "--glass" => {
                let scope = match next_value(flag, inline, &mut iter)? {
                    "window" => GlassScope::Window,
                    _ => GlassScope::Sidebar,
                };
                let glass = Glass {
                    tint: 29,
                    scope,
                    ..Glass::default()
                };
                let glass = Some(glass);
                backdrop.dark = WindowLook { glass, fade: 0 };
                backdrop.light = backdrop.dark;
            }
            "--skin" => {
                let raw = next_value(flag, inline, &mut iter)?;
                skin = parse_skin(raw).map_err(|msg| anyhow::anyhow!("{msg}"))?;
            }
            "--width" => width = Some(parse_dim(flag, next_value(flag, inline, &mut iter)?)?),
            "--height" => height = Some(parse_dim(flag, next_value(flag, inline, &mut iter)?)?),
            "--scale" => {
                let raw = next_value(flag, inline, &mut iter)?;
                let parsed: f32 = raw
                    .trim()
                    .parse()
                    .with_context(|| format!("invalid --scale '{raw}'"))?;
                if !parsed.is_finite() || parsed <= 0.0 || parsed > 8.0 {
                    bail!("--scale must be finite and in (0, 8], got {parsed}");
                }
                scale = parsed;
            }
            "--fonts-dir" => fonts_dir = PathBuf::from(next_value(flag, inline, &mut iter)?),
            other => bail!("unknown argument '{other}'"),
        }
    }

    let fixture = fixture.context("--fixture is required")?;
    let out = out.context("--out is required")?;
    let (_, fixture_meta) = open_regular_nofollow(&fixture).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            anyhow::anyhow!("fixture file does not exist: {}", fixture.display())
        } else {
            anyhow::anyhow!(
                "fixture file is not a regular file: {} ({err})",
                fixture.display()
            )
        }
    })?;
    anyhow::ensure!(
        fixture_meta.len() <= MAX_JSON_BYTES,
        "fixture file exceeds maximum JSON size of {MAX_JSON_BYTES} bytes: {}",
        fixture.display()
    );
    if let RefDir::Path(ref dir) = ref_dir {
        anyhow::ensure!(
            dir.is_dir(),
            "ref directory does not exist: {}",
            dir.display()
        );
    }
    Ok(Some(CliConfig {
        fixture,
        out,
        states,
        states_json,
        ref_dir,
        collapsed_rail,
        side_sheet,
        skin,
        backdrop,
        width,
        height,
        scale,
        fonts_dir,
    }))
}

fn is_safe_state_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && !id.contains("..")
        && !id
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '\0') || c.is_control() || c.is_whitespace())
        && STATE_PRESET_IDS.contains(&id)
}

fn parse_clip_rect(val: &Value) -> Option<ClipRect> {
    let f = |k: &str| u32::try_from(val.get(k)?.as_u64()?).ok();
    let (x, y, w, h) = (f("x")?, f("y")?, f("width")?, f("height")?);
    (w > 0 && h > 0).then_some((x, y, w, h))
}

fn resolve_clip(entry: &Value, id: &str, ref_dir: Option<&Path>) -> Option<ClipRect> {
    if !is_safe_state_id(id) {
        return None;
    }
    let clip = entry.get("clip").filter(|v| !v.is_null())?;
    let from_ref = || {
        let dir = clip.get("selector")?.as_str().and(ref_dir)?;
        let raw =
            read_json_file_bounded(&dir.join(format!("{id}.meta.json")), MAX_JSON_BYTES).ok()?;
        parse_clip_rect(serde_json::from_str::<Value>(&raw).ok()?.get("clip")?)
    };
    parse_clip_rect(clip)
        .or_else(from_ref)
        .or_else(|| parse_clip_rect(clip.get("fallback")?))
}

fn apply_clip(rgba: RgbaImage, (cx, cy, cw, ch): ClipRect, scale: f32) -> RgbaImage {
    let (iw, ih) = (rgba.width(), rgba.height());
    if iw == 0 || ih == 0 {
        return rgba;
    }
    let sc = |v: u32| (f64::from(v) * f64::from(scale)).round() as u32;
    let (x, y) = (sc(cx).min(iw - 1), sc(cy).min(ih - 1));
    let (w, h) = (sc(cw).max(1).min(iw - x), sc(ch).max(1).min(ih - y));
    image::imageops::crop_imm(&rgba, x, y, w, h).to_image()
}

fn load_state_catalog(
    path: &Path,
    ref_dir: &RefDir,
) -> Result<(Vec<String>, HashMap<String, StateSpec>)> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok((
                STATE_PRESET_IDS.iter().map(|s| (*s).to_owned()).collect(),
                HashMap::new(),
            ));
        }
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
        Ok(_) => {}
    }
    let default_ref = match ref_dir {
        RefDir::Auto => path
            .parent()
            .map(|p| p.join("captures/ref-baseline"))
            .filter(|p| p.is_dir()),
        RefDir::None | RefDir::Path(_) => None,
    };
    let resolved_ref = match ref_dir {
        RefDir::Auto => default_ref.as_deref(),
        RefDir::None => None,
        RefDir::Path(p) => Some(p.as_path()),
    };
    let text = read_json_file_bounded(path, MAX_JSON_BYTES)?;
    let root: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    anyhow::ensure!(
        root.is_object(),
        "state catalog root must be a JSON object: {}",
        path.display()
    );
    let mut presets: HashMap<String, (u32, u32)> = HashMap::new();
    if let Some(vp) = root.get("viewport_presets") {
        let map = vp.as_object().with_context(|| {
            format!(
                "'viewport_presets' must be a JSON object in {}",
                path.display()
            )
        })?;
        for (name, val) in map {
            let (Some(w_raw), Some(h_raw)) = (
                val.get("width").and_then(Value::as_u64),
                val.get("height").and_then(Value::as_u64),
            ) else {
                bail!(
                    "invalid viewport_preset '{name}' dimensions in {}",
                    path.display()
                );
            };
            let w = u32::try_from(w_raw)
                .ok()
                .and_then(|v| validate_dim("viewport width", v).ok())
                .with_context(|| {
                    format!(
                        "invalid viewport_preset '{name}' width {w_raw} in {}",
                        path.display()
                    )
                })?;
            let h = u32::try_from(h_raw)
                .ok()
                .and_then(|v| validate_dim("viewport height", v).ok())
                .with_context(|| {
                    format!(
                        "invalid viewport_preset '{name}' height {h_raw} in {}",
                        path.display()
                    )
                })?;
            presets.insert(name.clone(), (w, h));
        }
    }
    let states_val = root.get("states");
    if let Some(sv) = states_val {
        anyhow::ensure!(
            sv.is_array(),
            "'states' must be a JSON array in {}",
            path.display()
        );
    }
    let (mut ordered_ids, mut specs) = (Vec::new(), HashMap::new());
    for (idx, entry) in states_val
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let id = entry.get("id").and_then(Value::as_str).with_context(|| {
            format!("missing string 'id' at states[{idx}] in {}", path.display())
        })?;
        anyhow::ensure!(
            is_safe_state_id(id),
            "invalid or unknown state preset '{id}' in {}",
            path.display()
        );
        let (w, h) = match entry.get("viewport") {
            None | Some(Value::Null) => {
                preset_viewport(id).unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT))
            }
            Some(Value::String(s)) => {
                if let Some(&dims) = presets.get(s) {
                    dims
                } else {
                    let (a, b) = s
                        .split_once('x')
                        .or_else(|| s.split_once('X'))
                        .with_context(|| {
                            format!(
                                "invalid viewport '{s}' for state '{id}' in {}",
                                path.display()
                            )
                        })?;
                    (
                        parse_dim("viewport width", a)?,
                        parse_dim("viewport height", b)?,
                    )
                }
            }
            Some(_) => bail!(
                "viewport must be a string for state '{id}' in {}",
                path.display()
            ),
        };
        let theme = if entry["theme"].as_str() == Some("light") {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        let clip = if matches!(ref_dir, RefDir::None) {
            None
        } else {
            resolve_clip(entry, id, resolved_ref)
        };
        ordered_ids.push(id.to_owned());
        specs.insert(id.to_owned(), (w, h, theme, clip));
    }
    Ok((ordered_ids, specs))
}

fn resolve_state_list(raw: &str, ordered_ids: &[String]) -> Result<Vec<String>> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") {
        anyhow::ensure!(!ordered_ids.is_empty(), "no states available in catalog");
        for id in ordered_ids {
            anyhow::ensure!(
                is_safe_state_id(id),
                "invalid or unknown state preset '{id}'"
            );
        }
        return Ok(ordered_ids.to_vec());
    }
    let list: Vec<String> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    anyhow::ensure!(!list.is_empty(), "--states resolved to an empty list");
    for id in &list {
        anyhow::ensure!(is_safe_state_id(id), "unknown state preset '{id}'");
    }
    Ok(list)
}

fn pixel_stats(img: &RgbaImage) -> (f64, bool) {
    let (mut r_sum, mut g_sum, mut b_sum) = (0u64, 0u64, 0u64);
    let mut first: Option<[u8; 3]> = None;
    let mut has_variance = false;
    for chunk in img.as_raw().as_chunks::<4>().0 {
        let rgb = [chunk[0], chunk[1], chunk[2]];
        match first {
            Some(ref_rgb) if !has_variance && rgb != ref_rgb => has_variance = true,
            None => first = Some(rgb),
            _ => {}
        }
        r_sum += u64::from(rgb[0]);
        g_sum += u64::from(rgb[1]);
        b_sum += u64::from(rgb[2]);
    }
    let total = (img.width() as f64 * img.height() as f64).max(1.0);
    let mean_luma = (0.2126 * r_sum as f64 + 0.7152 * g_sum as f64 + 0.0722 * b_sum as f64) / total;
    (mean_luma, has_variance)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

const FIXTURE_LOAD_FAILED_TITLE: &str = "Fixture load failed";

#[derive(Debug)]
struct FixtureLoadFailure(String);

impl std::fmt::Display for FixtureLoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FixtureLoadFailure {}

fn fixture_load_error(ws: &WingsWorkspace) -> Option<String> {
    if let Some(toast) = ws
        .shell
        .toasts
        .iter()
        .find(|t| t.title == FIXTURE_LOAD_FAILED_TITLE)
    {
        return Some(toast.message.clone().unwrap_or_else(|| toast.title.clone()));
    }
    if ws.connection_mode != ConnectionMode::Fixture {
        return Some(format!(
            "workspace entered {:?} instead of ConnectionMode::Fixture",
            ws.connection_mode
        ));
    }
    None
}

fn render_one(
    cx: &mut HeadlessAppContext,
    cfg: &CliConfig,
    state_id: &str,
    (spec_w, spec_h, theme, clip): StateSpec,
) -> Result<(PathBuf, RgbaImage, Vec<u8>)> {
    let (w, h) = (
        validate_dim("width", cfg.width.unwrap_or(spec_w))?,
        validate_dim("height", cfg.height.unwrap_or(spec_h))?,
    );
    let opts = RuntimeOptions {
        fixture_mode: true,
        fixture_path: Some(cfg.fixture.clone()),
        state_preset: Some(state_id.to_owned()),
        window_size: Some((w, h)),
        fonts_dir: Some(cfg.fonts_dir.clone()),
        single_instance_enabled: false,
        theme_mode: theme,
        skin: cfg.skin.to_owned(),
        ..RuntimeOptions::default()
    };

    let (collapsed_rail, backdrop) = (cfg.collapsed_rail, cfg.backdrop);
    cx.update(|app| register_globals(app, opts.clone(), None));
    let handle = cx.open_window(size(px(w as f32), px(h as f32)), move |window, app| {
        app.new(move |cx| {
            let mut ws = WingsWorkspace::new_for_options(opts, window, cx);
            ws.set_backdrop(backdrop, cx);
            if collapsed_rail {
                ws.shell.rail_collapsed = true;
            }
            if !ws.workspace.composer.focused {
                window.focus(&ws.focus, cx);
            }
            ws
        })
    })?;
    let any_handle = handle.into();
    if let Some(err) = handle.update(cx, |ws, _, _| fixture_load_error(ws))? {
        let _ = cx.update_window(any_handle, |_, window, _| window.remove_window());
        cx.run_until_parked();
        return Err(FixtureLoadFailure(format!(
            "fixture load failed for {} ({state_id}): {err}",
            cfg.fixture.display()
        ))
        .into());
    }
    // Always apply scale_factor explicitly because TestWindow defaults to 2.0.
    let capture_res: Result<RgbaImage> = (|| {
        cx.simulate_window_scale_factor_change(any_handle, cfg.scale);
        let _ = cx.update_window(any_handle, |_, window, _| window.activate_window());

        cx.run_until_parked();
        for _ in 0..SETTLE_FRAMES {
            // Lets a sheet slide in.
            cx.advance_clock(std::time::Duration::from_millis(400));
            let _ = handle.update(cx, |ws, _, _| {
                if cfg.side_sheet {
                    ws.shell.narrow.pin(Side::Left);
                }
                if ws.workspace.scroll_to_bottom {
                    ws.transcript_scroll.scroll_to_bottom();
                }
            });
            cx.update_window(any_handle, |_, window, app| {
                window.refresh();
                window.draw(app).clear(app);
            })?;
            cx.run_until_parked();
        }

        cx.capture_screenshot(any_handle)
    })();
    let _ = cx.update_window(any_handle, |_, window, _| window.remove_window());
    cx.run_until_parked();
    let mut rgba = capture_res?;
    if let Some(rect) = clip {
        rgba = apply_clip(rgba, rect, cfg.scale);
    }

    let mut png_bytes = Vec::new();
    rgba.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .context("encode RGBA image as PNG")?;
    anyhow::ensure!(
        is_safe_state_id(state_id),
        "invalid state preset '{state_id}'"
    );
    let out_path = cfg.out.join(format!("{state_id}.png"));
    write_file_atomic_nofollow(&out_path, &png_bytes)?;
    Ok((out_path, rgba, png_bytes))
}

fn ensure_output_dir(out: &Path) -> Result<()> {
    let normalized: PathBuf = out.components().collect();
    let target = if normalized.as_os_str().is_empty() {
        Path::new(".")
    } else {
        normalized.as_path()
    };
    let mut prefix = PathBuf::new();
    for comp in target.components() {
        if matches!(comp, Component::ParentDir) && !prefix.as_os_str().is_empty() {
            match fs::symlink_metadata(&prefix) {
                Ok(meta) => anyhow::ensure!(
                    meta.file_type().is_dir(),
                    "output path is not a regular directory: {}",
                    prefix.display()
                ),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    bail!(
                        "output path traverses '..' from missing directory: {}",
                        prefix.display()
                    );
                }
                Err(err) => return Err(err).with_context(|| format!("stat {}", prefix.display())),
            }
        }
        prefix.push(comp.as_os_str());
    }
    // Check `target` and walk upward to its deepest existing ancestor with `symlink_metadata`,
    // so symlinked host ancestors (such as `/var -> /private/var` or a symlinked `TMPDIR`) stay
    // usable when writing inside a real directory, while rejecting `link-out`, `link-out/`,
    // `link-out/.`, and `link-out/sub` before `create_dir_all`.
    let mut cursor = Some(target);
    while let Some(path) = cursor.filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                anyhow::ensure!(
                    meta.file_type().is_dir(),
                    "output path is not a regular directory: {}",
                    path.display()
                );
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                cursor = path.parent();
            }
            Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
        }
    }
    fs::create_dir_all(target).with_context(|| format!("mkdir {}", target.display()))?;
    let created =
        fs::symlink_metadata(target).with_context(|| format!("stat {}", target.display()))?;
    anyhow::ensure!(
        created.file_type().is_dir(),
        "output path is not a regular directory: {}",
        target.display()
    );
    Ok(())
}

fn run(cfg: CliConfig) -> Result<bool> {
    let total_start = Instant::now();
    let _ = read_json_file_bounded(&cfg.fixture, MAX_JSON_BYTES)
        .with_context(|| format!("validate fixture {}", cfg.fixture.display()))?;
    ensure_output_dir(&cfg.out)?;

    let (ordered_ids, specs) = load_state_catalog(&cfg.states_json, &cfg.ref_dir)?;
    let states = resolve_state_list(&cfg.states, &ordered_ids)?;
    let discovered_fonts = if cfg.fonts_dir.is_dir() {
        scan_font_assets(&cfg.fonts_dir)
    } else {
        Vec::new()
    };
    let assets = attach_fonts_to_assets(WingsAssets::new(), &discovered_fonts);
    let svg_count = assets.list("icons").map(|list| list.len()).unwrap_or(0);
    let icon_total = wings_icons::generated::Icon::ALL.len();

    let text_system = Arc::new(CosmicTextSystem::new(FALLBACK_FONT_FAMILY));
    let mut loaded_font_files = Vec::new();
    for font in &discovered_fonts {
        match text_system.add_fonts(vec![font.bytes.clone()]) {
            Ok(()) => loaded_font_files.push(font.asset_path.clone()),
            Err(err) => eprintln!("warn: rejected font {}: {err:#}", font.asset_path),
        }
    }
    let all_families = text_system.all_font_names();
    let matched_families: Vec<&str> = fs_io::EXPECTED_FAMILIES
        .iter()
        .copied()
        .filter(|fam| all_families.iter().any(|found| found == fam))
        .collect();

    println!(
        "render-states: skin={} states={} scale={:.2} svgs={}/{} fonts={}/{} matched_families=[{}]",
        cfg.skin,
        states.len(),
        cfg.scale,
        svg_count,
        icon_total,
        loaded_font_files.len(),
        discovered_fonts.len(),
        matched_families.join(", "),
    );

    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(assets), || {
        Ok(Some(Box::new(WgpuHeadlessRenderer::new()?)))
    });

    let mut entries = Vec::with_capacity(states.len());
    let (mut ok_count, mut error_count) = (0usize, 0usize);

    for state_id in &states {
        let spec = specs.get(state_id).copied().unwrap_or_else(|| {
            let (w, h) = preset_viewport(state_id).unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));
            (w, h, ThemeMode::Dark, None)
        });
        let started = Instant::now();
        let out_str = cfg
            .out
            .join(format!("{state_id}.png"))
            .display()
            .to_string();
        match render_one(&mut cx, &cfg, state_id, spec) {
            Ok((out_path, rgba, png_bytes)) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                let (mean_luma, has_variance) = pixel_stats(&rgba);
                let luma_rounded = (mean_luma * 10_000.0).round() / 10_000.0;
                println!(
                    "{state_id} {}x{} mean_luma={mean_luma:.2} elapsed_ms={elapsed_ms}",
                    rgba.width(),
                    rgba.height()
                );
                ok_count += 1;
                entries.push(json!({
                    "id": state_id, "state": state_id, "path": out_path.display().to_string(),
                    "width": rgba.width(), "height": rgba.height(), "png_bytes": png_bytes.len(),
                    "sha256": hex_lower(&Sha256::digest(&png_bytes)), "mean_luma": luma_rounded,
                    "has_variance": has_variance, "elapsed_ms": elapsed_ms, "status": "ok",
                }));
            }
            Err(err) if err.is::<FixtureLoadFailure>() => return Err(err),
            Err(err) => {
                let elapsed_ms = started.elapsed().as_millis() as u64;
                eprintln!("error: {state_id} elapsed_ms={elapsed_ms}: {err:#}");
                error_count += 1;
                entries.push(json!({
                    "id": state_id, "state": state_id, "path": out_str,
                    "has_variance": false, "elapsed_ms": elapsed_ms,
                    "status": "error", "error": format!("{err:#}"),
                }));
            }
        }
    }

    let total_elapsed_ms = total_start.elapsed().as_millis() as u64;
    let manifest = json!({
        "schema_version": 1, "tool": "wings-render-states", "renderer": "WgpuHeadlessRenderer",
        "text_system": "CosmicTextSystem", "skin": cfg.skin, "collapsed_rail": cfg.collapsed_rail, "scale": cfg.scale,
        "settle_frames": SETTLE_FRAMES, "svgs_loaded": svg_count, "svgs_total": icon_total,
        "fonts_discovered": discovered_fonts.len(), "fonts_loaded": loaded_font_files.len(),
        "font_files": loaded_font_files, "matched_families": matched_families,
        "out": cfg.out.display().to_string(), "captured_count": entries.len(),
        "ok_count": ok_count, "error_count": error_count, "total_elapsed_ms": total_elapsed_ms,
        "states": entries,
    });
    let manifest_path = cfg.out.join("capture-manifest.json");
    let manifest_bytes = format!("{}\n", serde_json::to_string_pretty(&manifest)?);
    write_file_atomic_nofollow(&manifest_path, manifest_bytes.as_bytes())?;
    println!(
        "READY {} ok={ok_count} error={error_count} total_elapsed_ms={total_elapsed_ms}",
        manifest_path.display()
    );
    Ok(error_count == 0)
}

fn main() -> ExitCode {
    wings_app::install_test_guards();
    wings_ui::set_capture_hide_caret(true);
    let args = match collect_utf8_args(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("wings-render-states: {err}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    let cfg = match parse_cli(&args) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            println!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("wings-render-states: {err}\n{}", usage());
            return ExitCode::from(2);
        }
    };
    match run(cfg) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(err) => {
            eprintln!("wings-render-states: {err:#}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests;
