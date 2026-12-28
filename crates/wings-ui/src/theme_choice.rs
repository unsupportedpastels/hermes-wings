//! Choosing a theme and a light, dark or system mode, and what that choice paints.

use gpui::Hsla;

use super::{Theme, ThemeMode, ThemeSkin};
use crate::theme_seeds::{CustomSkin, SkinSeeds};

impl Theme {
    /// Returns a copy of this theme with `skin` selected, clearing any custom theme.
    pub const fn with_skin(self, skin: ThemeSkin) -> Self {
        Self {
            skin,
            custom: None,
            mode: self.chosen,
            ..self
        }
    }

    /// Updates the active [`ThemeSkin`] in place, clearing any custom theme.
    pub fn set_skin(&mut self, skin: ThemeSkin) {
        *self = self.with_skin(skin);
    }

    /// Returns a copy of this theme painted from a theme's own colors. The background of the chosen
    /// palette decides [`Self::mode`], as `renderedModeFor` does.
    pub fn with_custom_skin(self, skin: impl Into<CustomSkin>) -> Self {
        Self {
            skin: ThemeSkin::Custom,
            custom: Some(skin.into()),
            ..self
        }
        .painted()
    }

    /// Returns a copy with the built-in theme `name`, or `None` for any other name.
    pub fn with_builtin(self, name: &str) -> Option<Self> {
        match ThemeSkin::from_slug(name) {
            Some(skin) => Some(self.with_skin(skin)),
            None => CustomSkin::builtin(name).map(|skin| self.with_custom_skin(skin)),
        }
    }

    fn painted(self) -> Self {
        let mode = match self.custom_skin() {
            Some(seeds) if seeds.is_dark() => ThemeMode::Dark,
            Some(_) => ThemeMode::Light,
            None => self.chosen,
        };
        Self { mode, ..self }
    }

    /// Returns the palette in use from the active custom theme, if any.
    pub fn custom_skin(&self) -> Option<&SkinSeeds> {
        let skin = self.custom.as_ref()?;
        Some(skin.pick(self.chosen.is_dark()))
    }

    /// Returns `true` when a custom theme is active.
    pub const fn has_custom_skin(&self) -> bool {
        self.custom.is_some()
    }

    /// Both palettes of the active custom theme, for saving.
    pub const fn custom_palettes(&self) -> Option<&CustomSkin> {
        self.custom.as_ref()
    }

    /// Returns a copy of this theme with `mode` chosen.
    pub fn with_mode(self, mode: ThemeMode) -> Self {
        Self {
            chosen: mode,
            follows_system: false,
            ..self
        }
        .painted()
    }

    /// Returns a copy that follows the operating system, which currently shows `mode`.
    pub fn with_system_mode(self, mode: ThemeMode) -> Self {
        Self {
            follows_system: true,
            ..self.with_mode(mode)
        }
    }

    /// The mode that was chosen, which a theme may paint differently.
    pub const fn chosen_mode(&self) -> ThemeMode {
        self.chosen
    }

    /// Whether the mode follows the operating system.
    pub const fn follows_system(&self) -> bool {
        self.follows_system
    }

    /// Returns a copy with the accent, spacing and bubble settings of `other`, which are the same
    /// for every agent.
    pub const fn with_settings_of(self, other: &Self) -> Self {
        Self {
            accent: other.accent,
            compact: other.compact,
            bubble_transparency: other.bubble_transparency,
            ..self
        }
    }

    /// Returns a copy with Compact spacing on or off (Settings, Appearance, Spacing).
    pub const fn with_compact(self, compact: bool) -> Self {
        Self { compact, ..self }
    }

    /// Whether lists use Compact spacing. Sidebar views pick their row heights from it.
    pub const fn is_compact(&self) -> bool {
        self.compact
    }

    /// Returns a copy whose own message bubbles are `percent` see-through (at most 100).
    pub const fn with_bubble_transparency(self, percent: u8) -> Self {
        let bubble_transparency = if percent > 100 { 100 } else { percent };
        Self {
            bubble_transparency,
            ..self
        }
    }

    /// How see-through the user's own message bubbles are, from 0 (solid) to 100.
    pub const fn bubble_transparency(&self) -> u8 {
        self.bubble_transparency
    }

    /// Thins the fill of the user's own message bubble by that setting.
    pub fn bubble_fill(&self, fill: Hsla) -> Hsla {
        fill.opacity(1.0 - f32::from(self.bubble_transparency) / 100.0)
    }
}
