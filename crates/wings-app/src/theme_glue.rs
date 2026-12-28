//! Picks the theme and the light, dark or system mode, and shows the choice in every window.
//!
//! Mirrors `apps/desktop/src/themes/context.tsx` and `user-themes.ts`: built-in themes win over
//! installed ones of the same name, and a name nothing resolves paints the default theme. Each
//! window wears the look of the agent it shows (see [`agents`]).

use std::path::Path;

use gpui::{App, BorrowAppContext, Context, Window};
use serde_json::{Map, Value};
use wings_ui::custom_skin::validate_skin_name;
use wings_ui::{CustomSkin, PortalAccent, Theme, ThemeMode, ThemeSkin};

use crate::RuntimeOptions;
use crate::globals::sync_window_appearance;
use crate::prefs::UiPrefs;
use crate::prefs::{default_agent, theme as saved};
use crate::workspace::WingsWorkspace;
use crate::workspace_mutations::norm_profile;

#[path = "theme_agents.rs"]
pub(crate) mod agents;
use agents::{Look, Looks, Records};

type Ws = WingsWorkspace;

pub(crate) const THEME_PREF_KEY: &str = "hermes-desktop-theme-v2";
pub(crate) const MODE_PREF_KEY: &str = "hermes-desktop-mode-v1";
/// The page's record of installed themes, accent copies included.
pub(crate) const USER_THEMES_PREF_KEY: &str = "hermes-desktop-user-themes-v1";
/// `themes/portal.ts` `name` and `label`.
const DEFAULT_THEME: &str = "portal";
const DEFAULT_THEME_LABEL: &str = "Hermes Portal";
const DENSITY_PREF_KEY: &str = "hermes.desktop.portalDensity.v1";
const BUBBLE_PREF_KEY: &str = "hermes.desktop.user-bubble-transparency.v1";
/// Names Desktop retired; a saved one paints the default theme.
const RETIRED: [&str; 3] = ["nous-light", "default", "gold"];

/// The canonical name of a theme Wings ships.
pub(crate) fn builtin_name(name: &str) -> Option<&'static str> {
    crate::parse_skin(name).ok()
}

/// Finds a usable installed theme called `name` in the page's record.
fn installed(record: &str, name: &str) -> Option<CustomSkin> {
    let record: Map<String, Value> = serde_json::from_str(record).ok()?;
    desktop_theme(record.get(name)?)
}

/// The palettes of a Desktop theme object, or `None` when it is not a usable one.
pub(crate) fn desktop_theme(theme: &Value) -> Option<CustomSkin> {
    let named = |key| theme.get(key).is_some_and(Value::is_string);
    if !named("name") || !named("label") {
        return None;
    }
    let palette = |key: &str| theme.get(key).and_then(Value::as_object);
    let base = theme.get("accentOf").and_then(Value::as_str);
    let color = |colors| move |key: &str| Map::get(colors, key).and_then(Value::as_str);
    CustomSkin::from_desktop_theme(
        color(palette("colors")?),
        palette("darkColors").map(color),
        base,
    )
}

/// What the operating system shows, with any appearance Wings forced cleared first.
fn system_mode(cx: &App) -> ThemeMode {
    cx.set_window_appearance(None);
    ThemeMode::from_window_appearance(cx.window_appearance())
}

/// The theme and its name for a new window, before its first paint.
pub(crate) fn startup_theme(
    options: &RuntimeOptions,
    prefs: &UiPrefs,
    pick: (&str, ThemeMode),
    accent: PortalAccent,
    cx: &mut App,
) -> (Theme, String) {
    startup_theme_at(options, prefs, pick, accent, None, cx)
}

fn startup_theme_at(
    options: &RuntimeOptions,
    prefs: &UiPrefs,
    (skin, mode): (&str, ThemeMode),
    accent: PortalAccent,
    path: Option<&Path>,
    cx: &mut App,
) -> (Theme, String) {
    let mut theme = Theme::new(mode, accent);
    let preset = options.state_preset.is_some();
    if !preset && !options.theme_explicit {
        // Nothing saved follows the system, as Desktop does; isolated runs stay reproducible.
        let unset = prefs.theme_dark.is_none()
            && !options.fixture_mode
            && options.fixture_path.is_none()
            && !wings_protocol::credentials::os_keychain_denied();
        if prefs.theme_system.unwrap_or(unset) {
            theme = theme.with_system_mode(system_mode(cx));
        }
    }
    let shared = match path {
        _ if preset => Default::default(),
        Some(path) => crate::prefs::load_shared_ui_prefs_from(path),
        None => crate::prefs::load_shared_ui_prefs(),
    };
    theme = with_display_prefs(theme, &shared, |raw| Some(raw));
    theme = match (theme.with_builtin(skin), prefs.theme_palette) {
        (Some(theme), _) => theme,
        (None, Some(palette)) if prefs.skin == skin => theme.with_custom_skin(palette),
        _ => theme,
    };
    if preset {
        return (theme, skin.to_owned());
    }
    if !cx.has_global::<Looks>() {
        let (mut agent, palettes) = saved::load_looks(path);
        // Wings opens the default agent at launch, whatever was on screen last.
        let route = path.map_or_else(default_agent::load, default_agent::load_from);
        if let Some(route) = route {
            agent = route.profile;
        }
        let base = Look::new(skin, &theme);
        let record = saved::load_user_themes(path);
        let mut looks = Looks::load(&base, &shared, (agent, palettes), record);
        looks.fixed = options.skin_explicit || options.theme_explicit;
        cx.set_global(looks);
    }
    let looks = cx.global::<Looks>();
    let look = looks.resolve(&looks.agent);
    (look.paint(theme, cx), look.skin)
}

/// Prepares a new window: interface mode, its agent's look, and light and dark changes of the
/// operating system.
pub(crate) fn attach(ws: &mut Ws, window: &mut Window, cx: &mut Context<Ws>) {
    crate::interface_mode::attach(ws, cx);
    crate::agent_requests::tips::start(ws, cx);
    let looks = table(ws, cx);
    if ws.look.agent.is_empty() {
        ws.look.agent.clone_from(&looks.agent);
    }
    ws.look.base = looks.base();
    let sub = cx.observe_window_appearance(window, |ws, window, cx| {
        os_changed(
            ws,
            ThemeMode::from_window_appearance(window.appearance()),
            cx,
        );
    });
    ws._subscriptions.push(sub);
    let sub = cx.observe_window_activation(window, |ws, window, cx| {
        if window.is_window_active() {
            came_to_front(ws, None, cx);
        }
    });
    ws._subscriptions.push(sub);
}

/// The window in front decides the appearance of the app and the look of the next launch.
fn came_to_front(ws: &Ws, path: Option<&Path>, cx: &mut Context<Ws>) {
    if ws.options.state_preset.is_some() {
        return;
    }
    let (id, theme, agent) = (cx.entity_id(), ws.theme, ws.look.agent.clone());
    let moved = cx.update_default_global::<Looks, _>(|looks, _| {
        looks.front = Some((id, theme));
        std::mem::replace(&mut looks.agent, agent.clone()) != agent
    });
    sync_window_appearance(theme, cx);
    if moved {
        save_looks(ws, None, path, cx);
    }
}

fn os_changed(ws: &mut Ws, mode: ThemeMode, cx: &mut Context<Ws>) {
    // While the window in front forces a side, the report is about that side and not the system.
    let front = cx.try_global::<Looks>().and_then(|looks| looks.front);
    if front.is_some_and(|(_, theme)| !theme.follows_system()) {
        return;
    }
    if ws.theme.follows_system() && ws.theme.chosen_mode() != mode {
        let (theme, skin) = (ws.theme.with_system_mode(mode), ws.skin.clone());
        show(ws, theme, &skin, cx);
        ws.secondary.sync_theme(ws.theme, cx);
    }
}

/// Paints `theme` in this window, without recording it as a choice.
pub(crate) fn show(ws: &mut Ws, theme: Theme, skin: &str, cx: &mut Context<Ws>) {
    ws.theme = theme;
    if ws.skin != skin {
        ws.skin = skin.to_owned();
        ws.secondary.skin = skin.to_owned();
    }
    theme.set_global(cx);
    sync_appearance(theme, cx);
    ws.secondary.sync_background(theme, cx);
    cx.notify();
}

/// Matches the appearance of the app to the window in front, which may be this one.
fn sync_appearance(theme: Theme, cx: &mut Context<Ws>) {
    let id = cx.entity_id();
    let front = cx.has_global::<Looks>().then(|| {
        cx.update_global::<Looks, _>(|looks, _| {
            if let Some((front, shown)) = &mut looks.front
                && *front == id
            {
                *shown = theme;
            }
            looks.front
        })
    });
    let front = front.flatten().map_or(theme, |(_, shown)| shown);
    sync_window_appearance(front, cx);
}

/// The looks of every agent. A preset window has its own and shares nothing.
fn table(ws: &Ws, cx: &App) -> Looks {
    let shared = cx.try_global::<Looks>();
    match shared.filter(|_| ws.options.state_preset.is_none()) {
        Some(looks) => looks.clone(),
        None => {
            let base = Look::new(&ws.skin, &ws.theme);
            let agent = (ws.look.agent.clone(), Default::default());
            Looks::load(&base, &Default::default(), agent, None)
        }
    }
}

/// Wears the look of the agent this window now shows. Called before anything of that agent paints.
/// A chat of another machine keeps this machine's agent, whose name an agent there may share.
pub(crate) fn follow_agent(ws: &mut Ws, cx: &mut Context<Ws>) {
    follow_agent_at(ws, None, cx);
}

fn follow_agent_at(ws: &mut Ws, path: Option<&Path>, cx: &mut Context<Ws>) {
    let agent = norm_profile(crate::remote_tabs::home_profile(ws));
    if ws.look.agent == agent || ws.options.state_preset.is_some() {
        return;
    }
    let known = !ws.look.agent.is_empty();
    ws.look.agent = agent.to_owned();
    if !known {
        // A window that never asked for a look keeps the one it was built with.
        return;
    }
    wear_and_tell(ws, cx);
    let front = cx.try_global::<Looks>().and_then(|looks| looks.front);
    if front.is_none_or(|(id, _)| id == cx.entity_id()) {
        let agent = ws.look.agent.clone();
        cx.update_default_global::<Looks, _>(|looks, _| looks.agent = agent);
        save_looks(ws, None, path, cx);
    }
}

fn wear_and_tell(ws: &mut Ws, cx: &mut Context<Ws>) -> bool {
    let changed = wear(ws, cx);
    if changed {
        ws.secondary.sync_theme(ws.theme, cx);
    }
    changed
}

/// Paints the look of this window's agent; `true` when that changed anything. The page still has
/// to be told.
fn wear(ws: &mut Ws, cx: &mut Context<Ws>) -> bool {
    let looks = table(ws, cx);
    ws.look.base = looks.base();
    let look = looks.resolve(&ws.look.agent);
    let theme = look.paint(ws.theme, cx);
    if theme == ws.theme && look.skin == ws.skin {
        return false;
    }
    show(ws, theme, &look.skin, cx);
    true
}

/// Runs at the start of a window's paint: windows on different agents share one app-wide theme,
/// which some child views read.
pub(crate) fn before_paint(ws: &mut Ws, cx: &mut Context<Ws>) {
    if !ws.is_live_mode() {
        follow_agent(ws, cx);
    }
    if Theme::current(cx) != ws.theme {
        ws.theme.set_global(cx);
    }
}

/// Keeps this window's theme as its agent's pick, and repaints the windows that wear it too.
pub(crate) fn commit(ws: &mut Ws, cx: &mut Context<Ws>) {
    commit_at(ws, None, cx);
}

fn commit_at(ws: &mut Ws, path: Option<&Path>, cx: &mut Context<Ws>) {
    let mut looks = table(ws, cx);
    let before = looks.records();
    let picked = looks.assign(&ws.look.agent, &Look::new(&ws.skin, &ws.theme));
    ws.look.base = looks.base();
    if ws.options.state_preset.is_some() {
        return;
    }
    let records = looks.records();
    cx.set_global(looks);
    if picked.is_some() {
        save_looks(ws, picked.as_ref(), path, cx);
    }
    if records != before {
        keep_records(ws, &records);
        // The page reads its agent's pick from these records, not from the theme message.
        crate::inline_preview_glue::push_snapshot(&ws.secondary, ws.theme, cx);
    }
    ws.persist_ui_prefs();
    let (from, own) = (ws.theme, cx.entity_id());
    cx.defer(move |cx| {
        for window in cx.windows() {
            let Some(window) = window.downcast::<Ws>() else {
                continue;
            };
            // A window that closed in the meantime has nothing to repaint.
            let _ = window.update(cx, |ws, _, cx| {
                if cx.entity_id() == own || ws.options.state_preset.is_some() {
                    return;
                }
                let theme = ws.theme.with_settings_of(&from);
                let restyled = theme != ws.theme;
                ws.theme = theme;
                keep_records(ws, &records);
                if !wear_and_tell(ws, cx) && restyled {
                    let skin = ws.skin.clone();
                    show(ws, theme, &skin, cx);
                    ws.secondary.sync_theme(theme, cx);
                }
            });
        }
    });
}

/// Pages this window opens later start with the current per-agent picks.
fn keep_records(ws: &mut Ws, records: &Records) {
    for (key, value) in records {
        let host = &mut ws.secondary.shared_prefs;
        host.set_entry(key.clone(), value.clone());
    }
}

fn save_looks(ws: &Ws, records: Option<&Records>, path: Option<&Path>, cx: &App) {
    if ws.options.state_preset.is_none()
        && let Some(looks) = cx.try_global::<Looks>()
        && let Err(err) = saved::save_looks(path, &looks.agent, looks.palettes(), records)
    {
        eprintln!("hermes-wings: failed to save the look of an agent: {err}");
    }
}

impl WingsWorkspace {
    /// Applies a built-in theme; unknown names are ignored.
    pub fn apply_skin(&mut self, skin: &str, cx: &mut Context<Self>) {
        let Some(name) = builtin_name(skin) else {
            return;
        };
        if let Some(theme) = self.theme.with_builtin(name) {
            show(self, theme, name, cx);
        }
    }

    /// Applies a theme Wings does not ship. A built-in name keeps the built-in palette.
    pub fn apply_custom_skin(
        &mut self,
        name: &str,
        palette: impl Into<CustomSkin>,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = validate_skin_name(name) else {
            return;
        };
        if builtin_name(name).is_some() {
            return self.apply_skin(name, cx);
        }
        show(self, self.theme.with_custom_skin(palette), name, cx);
    }
}

/// A theme the user can choose.
pub(crate) struct Choice {
    pub(crate) name: String,
    pub(crate) label: String,
    look: Option<CustomSkin>,
}

/// Every theme, built-in ones first, then the installed ones.
pub(crate) fn choices(ws: &Ws, cx: &App) -> Vec<Choice> {
    let built_in = |(name, label): (&str, &str)| Choice {
        name: name.to_owned(),
        label: label.to_owned(),
        look: None,
    };
    let others = wings_tokens::themes::generated::THEMES.iter();
    let own = std::iter::once((DEFAULT_THEME, DEFAULT_THEME_LABEL))
        .chain(others.map(|theme| (theme.name, theme.label)));
    let mut out: Vec<Choice> = own.map(built_in).collect();
    out.extend(table(ws, cx).installed_themes());
    out
}

/// `(theme, skin)` wearing the theme called `name`, or in another mode (`None` follows the
/// system). A theme that cannot show the present mode brings the one it can. `None` for an
/// unknown name.
pub(crate) fn dressed(
    ws: &Ws,
    (theme, skin): (Theme, &str),
    name: Option<&str>,
    mode: Option<Option<ThemeMode>>,
    cx: &App,
) -> Option<(Theme, String)> {
    let theme = match mode {
        None => theme,
        Some(Some(mode)) => theme.with_mode(mode),
        Some(None) => theme.with_system_mode(system_mode(cx)),
    };
    let Some(name) = name else {
        return Some((theme, skin.to_owned()));
    };
    if let Some(name) = builtin_name(name) {
        return Some((theme.with_builtin(name)?, name.to_owned()));
    }
    let choice = choices(ws, cx).into_iter().find(|c| c.name == name)?;
    let palette = choice.look?;
    let asked = theme.with_skin(ThemeSkin::Portal).mode;
    let worn = theme.with_custom_skin(palette);
    let worn = if worn.mode == asked {
        worn
    } else {
        theme.with_mode(worn.mode).with_custom_skin(palette)
    };
    Some((worn, name.to_owned()))
}

/// Applies the spacing and bubble transparency settings found in `values`. A key whose text is
/// missing was cleared, which means the default.
fn with_display_prefs<'a, V: 'a>(
    mut theme: Theme,
    values: impl IntoIterator<Item = (&'a String, &'a V)>,
    text: impl Fn(&'a V) -> Option<&'a str>,
) -> Theme {
    for (key, value) in values {
        let raw = text(value).unwrap_or_default();
        match key.as_str() {
            DENSITY_PREF_KEY => theme = theme.with_compact(raw == "compact"),
            BUBBLE_PREF_KEY => {
                // `clampIntensity`: a whole percentage, and anything unreadable is solid.
                let percent = raw.trim().parse::<f64>().ok().filter(|v| v.is_finite());
                let percent = percent.map_or(0.0, |v| v.round().clamp(0.0, 100.0));
                theme = theme.with_bubble_transparency(percent as u8);
            }
            _ => {}
        }
    }
    theme
}

/// Applies the themes, modes and installed themes of a preference write from the page. Returns
/// whether any window has something to repaint or save.
pub(crate) fn apply_prefs(
    ws: &mut Ws,
    values: &Map<String, Value>,
    path: Option<&Path>,
    cx: &mut Context<Ws>,
) -> bool {
    let mut changed = false;
    let theme = with_display_prefs(ws.theme, values, Value::as_str);
    if theme != ws.theme {
        let skin = ws.skin.clone();
        show(ws, theme, &skin, cx);
        changed = true;
    }
    let mut looks = table(ws, cx);
    let picked = looks.take_in(values);
    changed |= picked;
    if ws.options.state_preset.is_none() {
        // A theme that was only installed is kept for a later pick.
        cx.set_global(looks);
        if picked {
            wear(ws, cx);
            save_looks(ws, None, path, cx);
        }
    } else if picked {
        let look = looks.resolve(&ws.look.agent);
        let theme = look.paint(ws.theme, cx);
        show(ws, theme, &look.skin, cx);
    }
    let sent = values.get(USER_THEMES_PREF_KEY).map(Value::as_str);
    save_installed(ws, sent, path);
    changed
}

/// Keeps the page's installed themes. `None` means the write did not mention them.
fn save_installed(ws: &Ws, sent: Option<Option<&str>>, path: Option<&Path>) {
    if let Some(record) = sent
        && ws.options.state_preset.is_none()
        && let Err(err) = saved::save_user_themes(path, record)
    {
        eprintln!("hermes-wings: failed to save installed themes: {err}");
    }
}

/// Learns the installed themes of a page that starts with its own storage, without changing the
/// theme in use.
pub(crate) fn seed_installed(
    ws: &Ws,
    values: &Map<String, Value>,
    path: Option<&Path>,
    cx: &mut App,
) {
    if let Some(record) = values.get(USER_THEMES_PREF_KEY).and_then(Value::as_str)
        && saved::load_user_themes(path).is_none()
    {
        if ws.options.state_preset.is_none() && cx.has_global::<Looks>() {
            cx.update_global::<Looks, _>(|looks, _| looks.set_installed(Some(record)));
        }
        save_installed(ws, Some(Some(record)), path);
    }
}

/// The mode a page should be told: `system` stays `system`.
pub(crate) const fn mode_pref(theme: &Theme) -> &'static str {
    agents::Mode::of(theme).name()
}

/// Paints `skin` onto a theme, keeping the active custom palette for a name Wings does not ship.
pub(crate) fn resolve(theme: Theme, skin: &str) -> Theme {
    let name = skin.trim();
    if name.is_empty() {
        return theme;
    }
    if RETIRED.contains(&name.to_ascii_lowercase().as_str()) {
        return theme.with_skin(ThemeSkin::Portal);
    }
    match builtin_name(name).and_then(|name| theme.with_builtin(name)) {
        Some(theme) => theme,
        None => theme,
    }
}

#[cfg(test)]
#[path = "theme_glue_tests.rs"]
mod tests;
