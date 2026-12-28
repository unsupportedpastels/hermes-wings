//! Which theme and mode each agent wears.
//!
//! Mirrors the per-profile picks of `apps/desktop/src/themes/context.tsx`. A pick made while an
//! agent is on screen belongs to that agent and also becomes the general one, which every agent
//! without a pick of its own wears. The default agent has only the general one.

use std::collections::BTreeMap;

use gpui::{App, Global};
use serde_json::{Map, Value, json};
use wings_ui::{CustomSkin, Theme, ThemeMode};

use super::{
    MODE_PREF_KEY, THEME_PREF_KEY, USER_THEMES_PREF_KEY, builtin_name, installed, system_mode,
};
use crate::DEFAULT_SKIN;
use crate::prefs::SharedUiPrefs;

pub(crate) const AGENT_SKINS_KEY: &str = "hermes-desktop-profile-themes-v1";
pub(crate) const AGENT_MODES_KEY: &str = "hermes-desktop-profile-modes-v1";
const DEFAULT_AGENT: &str = "default";
/// Palettes kept for themes Wings does not ship.
pub(crate) const MAX_PALETTES: usize = 16;

pub(crate) type Records = BTreeMap<String, Option<String>>;
pub(crate) type Palettes = BTreeMap<String, CustomSkin>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    Light,
    Dark,
    #[default]
    System,
}

impl Mode {
    /// `normalizeMode`: anything unknown follows the system.
    pub(super) fn parse(raw: &str) -> Self {
        match raw.trim() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub(super) const fn of(theme: &Theme) -> Self {
        if theme.follows_system() {
            Self::System
        } else if theme.chosen_mode().is_dark() {
            Self::Dark
        } else {
            Self::Light
        }
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

/// A theme and a mode. `palette` is set for a theme Wings does not ship.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Look {
    pub(crate) skin: String,
    pub(crate) mode: Mode,
    pub(crate) palette: Option<CustomSkin>,
}

impl Look {
    pub(super) fn new(skin: &str, theme: &Theme) -> Self {
        let own = builtin_name(skin).is_none();
        Self {
            skin: skin.to_owned(),
            mode: Mode::of(theme),
            palette: theme.custom_palettes().copied().filter(|_| own),
        }
    }

    /// `theme` wearing this look; accent, spacing and the like stay.
    pub(super) fn paint(&self, theme: Theme, cx: &App) -> Theme {
        let theme = match self.mode {
            Mode::Light => theme.with_mode(ThemeMode::Light),
            Mode::Dark => theme.with_mode(ThemeMode::Dark),
            Mode::System if theme.follows_system() => theme,
            Mode::System => theme.with_system_mode(system_mode(cx)),
        };
        match self.palette {
            Some(palette) => theme.with_custom_skin(palette),
            None => theme.with_builtin(&self.skin).unwrap_or(theme),
        }
    }
}

/// What a window needs to know: its agent, and the general pick for the next save.
#[derive(Clone, Debug, Default)]
pub(crate) struct WindowLook {
    pub(crate) agent: String,
    pub(crate) base: Look,
}

impl WindowLook {
    /// The general pick to save: name, dark, whether it follows the system, and palette. Without
    /// one, what the window shows.
    pub(crate) fn general<'a>(
        &'a self,
        skin: &'a str,
        theme: &Theme,
    ) -> (&'a str, bool, bool, Option<CustomSkin>) {
        let (skin, mode, palette) = match self.base.skin.as_str() {
            "" => (skin, Mode::of(theme), theme.custom_palettes().copied()),
            base => (base, self.base.mode, self.base.palette),
        };
        let dark = match mode {
            Mode::System => theme.chosen_mode().is_dark(),
            mode => mode == Mode::Dark,
        };
        (skin, dark, mode == Mode::System, palette)
    }
}

/// Every agent's pick, shared by all windows.
#[derive(Clone, Debug, Default)]
pub(crate) struct Looks {
    skin: String,
    mode: Mode,
    skins: BTreeMap<String, String>,
    modes: BTreeMap<String, String>,
    palettes: Palettes,
    /// The page's installed themes.
    record: Option<String>,
    /// The agent shown last; the next launch starts with its look.
    pub(super) agent: String,
    /// The command line chose the look, so agents keep it until something is picked.
    pub(super) fixed: bool,
    /// The window in front and its theme, which decides the appearance of the app.
    pub(super) front: Option<(gpui::EntityId, Theme)>,
}

impl Global for Looks {}

/// `storedStringRecord`: anything but a map of strings is empty.
fn parse_record(raw: Option<&str>) -> BTreeMap<String, String> {
    let map: Map<String, Value> = raw
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    map.into_iter()
        .filter_map(|(key, value)| Some((key, value.as_str()?.to_owned())))
        .collect()
}

fn set<T: PartialEq>(slot: &mut T, value: T) -> bool {
    let changed = *slot != value;
    *slot = value;
    changed
}

impl Looks {
    /// Builds the table from what was saved. `base` is the general pick.
    pub(super) fn load(
        base: &Look,
        shared: &SharedUiPrefs,
        (agent, palettes): (String, Palettes),
        record: Option<String>,
    ) -> Self {
        let text = |key: &str| shared.get(key).map(String::as_str);
        let mut looks = Self {
            skin: base.skin.clone(),
            mode: base.mode,
            skins: parse_record(text(AGENT_SKINS_KEY)),
            modes: parse_record(text(AGENT_MODES_KEY)),
            palettes,
            record,
            agent,
            ..Self::default()
        };
        if let Some(palette) = base.palette {
            looks.keep_palette(&base.skin, palette);
        }
        looks
    }

    fn keep_palette(&mut self, name: &str, palette: CustomSkin) -> bool {
        if !self.palettes.contains_key(name) && self.palettes.len() >= MAX_PALETTES {
            let used =
                |key: &&String| **key == self.skin || self.skins.values().any(|skin| skin == *key);
            let spare = self.palettes.keys().find(|key| !used(key));
            let spare = spare.or_else(|| self.palettes.keys().next()).cloned();
            spare.and_then(|key| self.palettes.remove(&key));
        }
        self.palettes.insert(name.to_owned(), palette) != Some(palette)
    }

    /// The usable themes of the page's record, except one that shadows a built-in name.
    pub(super) fn installed_themes(&self) -> Vec<super::Choice> {
        let record = self.record.as_deref().unwrap_or_default();
        let record: Map<String, Value> = serde_json::from_str(record).unwrap_or_default();
        let known = record
            .iter()
            .filter(|(name, _)| builtin_name(name).is_none());
        let theme = |(name, value): (&String, &Value)| {
            Some(super::Choice {
                name: name.clone(),
                look: Some(super::desktop_theme(value)?),
                label: value.get("label")?.as_str()?.to_owned(),
            })
        };
        known.filter_map(theme).collect()
    }

    fn installed(&self, name: &str) -> Option<CustomSkin> {
        installed(self.record.as_deref()?, name)
    }

    /// The general pick, with its palette for the first paint of the next launch.
    pub(super) fn base(&self) -> Look {
        self.wear(&self.skin, self.mode)
    }

    /// The look of `agent`; a theme nothing resolves paints the default one.
    pub(super) fn resolve(&self, agent: &str) -> Look {
        let own = |record: &BTreeMap<String, String>| match agent {
            DEFAULT_AGENT | "" => None,
            _ if self.fixed => None,
            _ => record.get(agent).cloned(),
        };
        let mode = own(&self.modes).map_or(self.mode, |raw| Mode::parse(&raw));
        let skin = own(&self.skins).unwrap_or_else(|| self.skin.clone());
        self.wear(&skin, mode)
    }

    fn wear(&self, name: &str, mode: Mode) -> Look {
        let look = |skin: &str, palette| Look {
            skin: skin.to_owned(),
            mode,
            palette,
        };
        if let Some(name) = builtin_name(name) {
            return look(name, None);
        }
        let palette = self.installed(name);
        match palette.or_else(|| self.palettes.get(name).copied()) {
            Some(palette) => look(name, Some(palette)),
            None => look(DEFAULT_SKIN, None),
        }
    }

    /// Records what `agent` now wears as its pick. `None` when that is what it wore already.
    pub(super) fn assign(&mut self, agent: &str, look: &Look) -> Option<Records> {
        let now = self.resolve(agent);
        if *look == now {
            return None;
        }
        self.fixed = false;
        let named = !matches!(agent, DEFAULT_AGENT | "");
        if look.skin != now.skin || look.palette != now.palette {
            self.skin.clone_from(&look.skin);
            if named {
                self.skins.insert(agent.to_owned(), look.skin.clone());
            }
            if let Some(palette) = look.palette {
                self.keep_palette(&look.skin, palette);
            }
        }
        if look.mode != now.mode {
            self.mode = look.mode;
            if named {
                let mode = look.mode.name().to_owned();
                self.modes.insert(agent.to_owned(), mode);
            }
        }
        Some(self.records())
    }

    /// The per-agent records as the page stores them.
    pub(super) fn records(&self) -> Records {
        [
            (AGENT_SKINS_KEY, &self.skins),
            (AGENT_MODES_KEY, &self.modes),
        ]
        .into_iter()
        .map(|(key, map)| {
            let text = (!map.is_empty()).then(|| json!(map).to_string());
            (key.to_owned(), text)
        })
        .collect()
    }

    pub(super) fn palettes(&self) -> &Palettes {
        &self.palettes
    }

    /// Takes in a preference write of the page; `true` when it changed any pick.
    pub(super) fn take_in(&mut self, values: &Map<String, Value>) -> bool {
        let text = |key: &str| {
            let raw = values.get(key)?;
            (raw.is_string() || raw.is_null()).then(|| raw.as_str())
        };
        let mut changed = false;
        if let Some(record) = text(USER_THEMES_PREF_KEY) {
            changed |= self.set_installed(record);
        }
        if let Some(raw) = text(THEME_PREF_KEY) {
            let name = raw.unwrap_or(DEFAULT_SKIN).trim().to_owned();
            changed |= set(&mut self.skin, name);
        }
        if let Some(raw) = text(MODE_PREF_KEY) {
            let mode = Mode::parse(&raw.unwrap_or_default().to_ascii_lowercase());
            changed |= set(&mut self.mode, mode);
        }
        if let Some(raw) = text(AGENT_SKINS_KEY) {
            changed |= set(&mut self.skins, parse_record(raw));
        }
        if let Some(raw) = text(AGENT_MODES_KEY) {
            changed |= set(&mut self.modes, parse_record(raw));
        }
        let worn: Vec<String> = std::iter::once(&self.skin)
            .chain(self.skins.values())
            .filter(|name| builtin_name(name).is_none())
            .cloned()
            .collect();
        for name in worn {
            if let Some(palette) = self.installed(&name) {
                changed |= self.keep_palette(&name, palette);
            }
        }
        self.fixed &= !changed;
        changed
    }

    /// Replaces the installed themes. A removed one stops painting; a theme an agent sent was never
    /// in the record and stays.
    pub(super) fn set_installed(&mut self, record: Option<&str>) -> bool {
        let removed: Vec<String> = self
            .palettes
            .keys()
            .filter(|name| self.installed(name).is_some())
            .filter(|name| record.and_then(|new| installed(new, name)).is_none())
            .cloned()
            .collect();
        for name in &removed {
            self.palettes.remove(name);
        }
        self.record = record.map(str::to_owned);
        !removed.is_empty()
    }
}
