//! Turns the saved artwork and window transparency settings into what every window paints.
//!
//! Mirrors `apps/desktop/src/app/redesign/artwork.ts` and `apps/shared/src/translucency.ts`. The
//! result travels inside [`Theme`], so it is there before the first paint and follows a light or
//! dark switch by itself.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use gpui::{App, Context, Global, Window, WindowBackgroundAppearance, WindowId};
use serde_json::{Map, Value};
use wings_ui::artwork::{Artwork, ArtworkChoice};
use wings_ui::backdrop::sync_plates;
use wings_ui::{Backdrop, Frost, Glass, GlassScope, Theme, ThemeMode, WindowLook};
use wings_webview::native_window::{self, Material, WindowSupport};

use crate::prefs;
use crate::workspace::WingsWorkspace;

const ARTWORK_PREF_KEY: &str = "hermes.desktop.portalArtwork.v1";
const TRANSLUCENCY_PREF_KEY: &str = "hermes.desktop.translucency.v2";
/// `wings-prefs.json` key: the artwork the last rotating launch showed. Per device, as on Desktop.
const LAST_ARTWORK_KEY: &str = "last_artwork";
/// Desktop's untouched tint (`DEFAULT_VALUES`).
const DEFAULT_TINT: u8 = 29;

/// What this system can show behind a window right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Host {
    support: WindowSupport,
    windows: bool,
    /// The person asked the system for solid windows.
    solid: bool,
}

impl Host {
    fn current() -> Self {
        Self {
            support: native_window::support(),
            windows: cfg!(target_os = "windows"),
            solid: native_window::prefers_reduced_transparency(),
        }
    }
}

/// `clampIntensity`: a whole percentage; anything that is not a number counts as none.
fn percent(value: &Value) -> u8 {
    let number = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    let number = number.filter(|n| n.is_finite()).unwrap_or(0.0);
    number.round().clamp(0.0, 100.0) as u8
}

fn frost(value: &Value) -> Frost {
    match value.as_str() {
        Some("popover") => Frost::Popover,
        Some("titlebar") => Frost::Titlebar,
        Some("header") => Frost::Header,
        _ => Frost::UnderWindow,
    }
}

fn scope(value: &Value) -> GlassScope {
    match value.as_str() {
        Some("window") => GlassScope::Window,
        _ => GlassScope::Sidebar,
    }
}

/// The dark and light window looks a saved book resolves to (`normalizeBook`,
/// `resolveTranslucency`): the mode's own value, else the shared one, else the default.
fn window_looks(raw: Option<&str>, host: Host) -> (WindowLook, WindowLook) {
    if host.solid || !host.support.fade {
        return (WindowLook::SOLID, WindowLook::SOLID);
    }
    let book: Value = raw
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    // An old flat record tuned both modes at once.
    let flat = ["base", "light", "dark"].iter().all(|k| book[k].is_null());
    let base = if flat { &book } else { &book["base"] };
    let glass = host.support.glass
        && match book["mode"].as_str() {
            Some("glass") => true,
            Some("clear") => false,
            _ => !(flat && percent(&book["intensity"]) > 0),
        };
    let look = |mode: ThemeMode| {
        let own = match mode {
            ThemeMode::Dark => &book["dark"],
            ThemeMode::Light => &book["light"],
        };
        let get = |key: &str| own.get(key).or_else(|| base.get(key));
        let tint = get("intensity").map_or(DEFAULT_TINT, percent);
        if !glass {
            return WindowLook {
                glass: None,
                fade: tint,
            };
        }
        if tint == 0 {
            return WindowLook::SOLID;
        }
        let default_frost = match (host.windows, mode) {
            (true, _) => Frost::UnderWindow,
            (false, ThemeMode::Dark) => Frost::Titlebar,
            (false, ThemeMode::Light) => Frost::Header,
        };
        WindowLook {
            glass: Some(Glass {
                tint,
                scope: get("scope").map_or(GlassScope::Sidebar, scope),
                frost: get("material").map_or(default_frost, frost),
            }),
            fade: get("fade").map_or(0, percent),
        }
    };
    (look(ThemeMode::Dark), look(ThemeMode::Light))
}

/// Reads both settings. `rotate` names this launch's artwork when launches take turns.
fn resolve<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    host: Host,
    rotate: impl FnOnce() -> Artwork,
) -> Backdrop {
    let artwork = match ArtworkChoice::parse(get(ARTWORK_PREF_KEY)) {
        ArtworkChoice::None => None,
        ArtworkChoice::One(art) => Some(art),
        ArtworkChoice::Rotate => Some(rotate()),
    };
    let (dark, light) = window_looks(get(TRANSLUCENCY_PREF_KEY), host);
    Backdrop {
        artwork,
        dark,
        light,
    }
}

/// What windows let through in dark and light mode, for the log.
pub(crate) fn startup_state() -> String {
    let shared = prefs::prefs_aux::load_shared_ui_prefs();
    let raw = shared.get(TRANSLUCENCY_PREF_KEY).map(String::as_str);
    describe(raw, Host::current())
}

fn describe(raw: Option<&str>, host: Host) -> String {
    if !host.support.fade {
        return "not available on this system".to_owned();
    }
    if host.solid {
        return "off: the system asks for solid windows".to_owned();
    }
    let words = |look: WindowLook| match look.glass {
        Some(glass) => format!("glass {}%", glass.tint),
        None if look.fade > 0 => format!("faded {}%", look.fade),
        None => "off in Settings".to_owned(),
    };
    let (dark, light) = window_looks(raw, host);
    format!("dark mode {}, light mode {}", words(dark), words(light))
}

/// Moves the rotation on by one and remembers it for the next launch.
fn next_for_launch(path: Option<&Path>, mode: ThemeMode) -> Artwork {
    let saved = path.and_then(prefs::read_prefs_object);
    let last = saved.and_then(|obj| Artwork::parse(obj.get(LAST_ARTWORK_KEY)?.as_str()?));
    let next = Artwork::next(last, mode);
    if let Some(path) = path
        && let Err(err) = prefs::enqueue_key(path, LAST_ARTWORK_KEY, Some(next.name().into()))
    {
        eprintln!("hermes-wings: failed to remember the artwork: {err}");
    }
    next
}

/// The artwork every window of this launch shows while launches take turns.
fn launch_artwork(mode: ThemeMode) -> Artwork {
    static PICK: OnceLock<Artwork> = OnceLock::new();
    *PICK.get_or_init(|| next_for_launch(prefs::default_path().as_deref(), mode))
}

/// Keeps the rotation when the other preferences are saved.
pub(crate) fn preserve_last_artwork(prev: &Map<String, Value>, obj: &mut Map<String, Value>) {
    if let Some(last) = prev.get(LAST_ARTWORK_KEY).filter(|v| v.is_string()) {
        obj.insert(LAST_ARTWORK_KEY.to_owned(), last.clone());
    }
}

fn saved_backdrop(shared: &BTreeMap<String, String>, mode: ThemeMode) -> Backdrop {
    let get = |key: &str| shared.get(key).map(String::as_str);
    resolve(get, Host::current(), || launch_artwork(mode))
}

/// Adds the saved backdrop to a new window's theme. State presets and isolated runs stay plain so
/// they look the same everywhere.
pub(crate) fn init(theme: Theme, saved: bool) -> Theme {
    if !saved || wings_protocol::credentials::os_keychain_denied() {
        return theme;
    }
    let shared = prefs::prefs_aux::load_shared_ui_prefs();
    theme.with_backdrop(saved_backdrop(&shared, theme.mode))
}

/// Shows a changed artwork or transparency setting in every window.
pub(crate) fn apply_prefs(
    ws: &mut WingsWorkspace,
    updates: &BTreeMap<String, Option<String>>,
    cx: &mut Context<WingsWorkspace>,
) {
    crate::narrow_glue::apply_prefs(ws, updates, cx);
    crate::stage_texture::apply_prefs(updates, cx);
    let touched = |key| updates.contains_key(key);
    if touched(ARTWORK_PREF_KEY) || touched(TRANSLUCENCY_PREF_KEY) {
        refresh(ws, cx);
    }
}

fn refresh(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    let mut shared = prefs::prefs_aux::load_shared_ui_prefs();
    ws.secondary.shared_prefs.apply_to_prefs(&mut shared);
    let backdrop = saved_backdrop(&shared, ws.theme.mode);
    ws.set_backdrop(backdrop, cx);
    cx.defer(move |cx| {
        for window in cx.windows() {
            if let Some(window) = window.downcast::<WingsWorkspace>() {
                // A window that closed in the meantime has nothing to repaint.
                let _ = window.update(cx, |ws, _, cx| ws.set_backdrop(backdrop, cx));
            }
        }
    });
}

impl WingsWorkspace {
    /// Paints `backdrop` in this window and makes it the one new windows start from.
    pub fn set_backdrop(&mut self, backdrop: Backdrop, cx: &mut Context<Self>) {
        if self.theme.backdrop() == backdrop {
            return;
        }
        self.theme = self.theme.with_backdrop(backdrop);
        self.theme.set_global(cx);
        self.secondary.sync_theme(self.theme, cx);
        cx.notify();
    }
}

/// Follows the system's reduced transparency switch: it lives in another app, so coming back to
/// the window is when it can have changed.
pub(crate) fn attach(
    ws: &mut WingsWorkspace,
    window: &mut Window,
    cx: &mut Context<WingsWorkspace>,
) {
    if ws.options.state_preset.is_some() || wings_protocol::credentials::os_keychain_denied() {
        return;
    }
    let mut seen = Host::current();
    let sub = cx.observe_window_activation(window, move |ws, _, cx| {
        let now = Host::current();
        if std::mem::replace(&mut seen, now) != now {
            refresh(ws, cx);
        }
    });
    ws._subscriptions.push(sub);
}

/// The window backing for `theme`. macOS has one blur in GPUI, so every frost shares it there.
pub(crate) fn window_background(theme: &Theme) -> WindowBackgroundAppearance {
    use WindowBackgroundAppearance as Look;
    background_for(theme.glass(), cfg!(target_os = "windows"), Look::Opaque)
}

fn background_for(
    glass: Option<Glass>,
    windows: bool,
    solid: WindowBackgroundAppearance,
) -> WindowBackgroundAppearance {
    use WindowBackgroundAppearance as Look;
    match glass.map(|glass| glass.frost) {
        None => solid,
        Some(Frost::Popover) if windows => Look::MicaAltBackdrop,
        // The acrylic itself is `material_for`; this makes the window see-through.
        Some(_) if windows => Look::MicaBackdrop,
        Some(_) => Look::Blurred,
    }
}

/// `WINDOWS_MATERIAL_BY_FROST`.
fn material_for(glass: Option<Glass>) -> Material {
    match glass.map(|glass| glass.frost) {
        None => Material::None,
        Some(Frost::UnderWindow) => Material::Acrylic,
        Some(Frost::Popover) => Material::Tabbed,
        Some(Frost::Titlebar | Frost::Header) => Material::Mica,
    }
}

/// The backing each window has now, so the system is only asked when it changes.
#[derive(Default)]
struct Backings(HashMap<WindowId, Backing>);

#[derive(Clone, Copy, PartialEq)]
struct Backing {
    look: WindowBackgroundAppearance,
    fade: u8,
    /// Windows only: the material and whether it is dark.
    material: Option<(Material, bool)>,
}

impl Global for Backings {}

/// Gives `window` the plate and the backing `theme` needs. Runs before every paint.
pub(crate) fn sync_window(theme: &Theme, window: &mut Window, cx: &mut App) {
    sync_plates(theme, window, cx);
    let look = theme.window_look();
    let dark = theme.mode == ThemeMode::Dark;
    let next = Backing {
        look: window_background(theme),
        fade: look.fade,
        material: cfg!(target_os = "windows").then(|| (material_for(theme.glass()), dark)),
    };
    let id = window.window_handle().window_id();
    let solid = Backing {
        look: WindowBackgroundAppearance::Opaque,
        fade: 0,
        material: None,
    };
    let known = cx.try_global::<Backings>().and_then(|b| b.0.get(&id));
    let last = known.copied();
    if last.unwrap_or(solid) == next {
        return;
    }
    if !cx.has_global::<Backings>() {
        cx.on_window_closed(|cx, closed| {
            cx.default_global::<Backings>().0.remove(&closed);
        })
        .detach();
    }
    if last.map(|l| l.look) != Some(next.look) {
        window.set_background_appearance(next.look);
    }
    // After the look, which sets a material of its own.
    if let Some((material, dark)) = next.material {
        native_window::set_material(window, material, dark);
    }
    if last.map_or(0, |l| l.fade) != next.fade {
        native_window::set_opacity(window, look.opacity());
    }
    cx.default_global::<Backings>().0.insert(id, next);
}

#[cfg(test)]
#[path = "backdrop_tests.rs"]
mod tests;
