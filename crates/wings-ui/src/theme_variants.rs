//! Portal accent and built-in theme skin variants, plus custom `#rrggbb`
//! accent token derivation backed by [`crate::custom_skin`].

use std::fmt;

use wings_tokens::generated::{
    self, ColorPair, colors,
    skins::{self, SkinPalette},
};

use crate::custom_skin::{
    CustomAccentTokens, format_hex, mix_srgb, pack_rgb, pack_rgba, parse_hex_rgb,
};

const fn rgb_from_packed(packed: u32) -> [u8; 3] {
    let [r, g, b, _] = packed.to_be_bytes();
    [r, g, b]
}

const fn same_pair(packed: u32) -> ColorPair {
    ColorPair {
        light: packed,
        dark: packed,
    }
}

// Portal brand alpha ramps matching generated `ACCENT_COLORS` / CSS `color-mix`.
const ALPHA_6: u8 = 0x0f;
const ALPHA_8: u8 = 0x14;
const ALPHA_10: u8 = 0x1a;
const ALPHA_12: u8 = 0x1f;
const ALPHA_22: u8 = 0x38;
const ALPHA_25: u8 = 0x40;
const ALPHA_35: u8 = 0x59;
const ALPHA_38: u8 = 0x61;
const ALPHA_60: u8 = 0x99;

/// The eight Portal accent swatches matching `wings_tokens::generated::ACCENT_NAMES`,
/// plus an arbitrary strict `#rrggbb` custom sRGB accent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PortalAccent {
    /// Default Portal cobalt blue swatch.
    #[default]
    Blue,
    /// Violet swatch.
    Violet,
    /// Pink swatch.
    Pink,
    /// Red swatch.
    Red,
    /// Orange swatch.
    Orange,
    /// Yellow swatch.
    Yellow,
    /// Green swatch.
    Green,
    /// Cyan swatch.
    Cyan,
    /// Custom sRGB accent (`#rrggbb`).
    Custom([u8; 3]),
}

impl PortalAccent {
    /// All eight built-in Portal accents in `ACCENT_NAMES` order.
    pub const ALL: [Self; 8] = [
        Self::Blue,
        Self::Violet,
        Self::Pink,
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Cyan,
    ];

    /// Index into `wings_tokens::generated::ACCENT_NAMES` and `ACCENT_COLORS`.
    ///
    /// Custom accents return `0` and are resolved via [`CustomAccentTokens`].
    pub const fn index(self) -> usize {
        match self {
            Self::Blue | Self::Custom(_) => 0,
            Self::Violet => 1,
            Self::Pink => 2,
            Self::Red => 3,
            Self::Orange => 4,
            Self::Yellow => 5,
            Self::Green => 6,
            Self::Cyan => 7,
        }
    }

    /// Lowercase token identifier matching `ACCENT_NAMES`, or `"custom"`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Custom(_) => "custom",
            preset => generated::ACCENT_NAMES[preset.index()],
        }
    }

    /// Returns the canonical preset slug or lowercase `#rrggbb` hex string.
    pub fn to_slug_string(self) -> String {
        match self {
            Self::Custom(rgb) => format_hex(rgb),
            preset => preset.name().to_owned(),
        }
    }

    /// Parses a lowercase accent identifier from `ACCENT_NAMES` or a strict
    /// 7-byte `#rrggbb` hex color (case-insensitive, no surrounding whitespace).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "blue" => Some(Self::Blue),
            "violet" => Some(Self::Violet),
            "pink" => Some(Self::Pink),
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "cyan" => Some(Self::Cyan),
            _ => parse_hex_rgb(name).map(Self::Custom),
        }
    }
}

impl fmt::Display for PortalAccent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Custom(rgb) => f.write_str(&format_hex(rgb)),
            preset => f.write_str(preset.name()),
        }
    }
}

/// Derives the light/dark [`ColorPair`] for an accent-varying CSS token name
/// (without leading `--`) from a custom sRGB fill triple.
pub(super) fn custom_accent_pair(rgb: [u8; 3], key: &str) -> Option<ColorPair> {
    let t = CustomAccentTokens::from_rgb(rgb);
    let black = rgb_from_packed(colors::PORTAL_RAW_BLACK.dark);
    let ui_light = rgb_from_packed(colors::UI_BASE.light);
    let ui_dark = rgb_from_packed(colors::UI_BASE.dark);
    Some(match key {
        "color-ds-brand" | "portal-raw-accent" | "portal-surface-brand" => {
            same_pair(pack_rgb(t.fill))
        }
        "color-ds-brand-ink"
        | "portal-focus-ring-color"
        | "portal-text-brand"
        | "portal-thumb-frame-selected" => ColorPair {
            light: pack_rgb(t.light),
            dark: pack_rgb(t.dark),
        },
        "color-ds-brand-selected" | "portal-surface-brand-selected" => ColorPair {
            light: pack_rgba(t.fill, ALPHA_12),
            dark: pack_rgba(t.fill, ALPHA_25),
        },
        "color-ds-on-brand" | "portal-raw-accent-on" | "portal-text-on-brand" => {
            same_pair(pack_rgb(t.on))
        }
        "msg-chip-brand-fill" => ColorPair {
            light: pack_rgba(t.fill, ALPHA_12),
            dark: pack_rgb(t.fill),
        },
        "msg-chip-brand-ink" => ColorPair {
            light: pack_rgb(t.light),
            dark: pack_rgb(t.on),
        },
        "portal-nav-collapse-outline" => same_pair(pack_rgba(t.fill, ALPHA_35)),
        "portal-nav-collapse-tint" => same_pair(pack_rgba(t.fill, ALPHA_6)),
        "portal-nav-handle-hover" | "portal-raw-brand-60" => same_pair(pack_rgba(t.fill, ALPHA_60)),
        "portal-raw-accent-ink-dark" => same_pair(pack_rgb(t.dark)),
        "portal-raw-accent-ink-light" => same_pair(pack_rgb(t.light)),
        "portal-raw-brand-8" => same_pair(pack_rgba(t.fill, ALPHA_8)),
        "portal-raw-brand-10" | "portal-surface-brand-card" => {
            same_pair(pack_rgba(t.fill, ALPHA_10))
        }
        "portal-raw-brand-12" => same_pair(pack_rgba(t.fill, ALPHA_12)),
        "portal-raw-brand-25" => same_pair(pack_rgba(t.fill, ALPHA_25)),
        "portal-sidebar-count-fill" => ColorPair {
            light: pack_rgba(t.fill, ALPHA_10),
            dark: pack_rgba(t.fill, ALPHA_25),
        },
        "portal-sidebar-row-selected" => ColorPair {
            light: pack_rgba(t.fill, ALPHA_12),
            dark: colors::PORTAL_SIDEBAR_ROW_SELECTED.dark,
        },
        "portal-sidebar-row-selected-rule" => ColorPair {
            light: pack_rgba(t.light, ALPHA_38),
            dark: colors::PORTAL_SIDEBAR_ROW_SELECTED_RULE.dark,
        },
        "portal-surface-brand-chip-hover" => same_pair(pack_rgb(mix_srgb(t.fill, t.on, 0.15))),
        "portal-surface-brand-hover" => ColorPair {
            light: pack_rgb(mix_srgb(t.fill, ui_light, 0.14)),
            dark: pack_rgb(mix_srgb(t.fill, ui_dark, 0.14)),
        },
        "portal-surface-brand-pressed" => same_pair(pack_rgb(mix_srgb(t.fill, black, 0.20))),
        "portal-surface-brand-tile-hover" => same_pair(pack_rgb(mix_srgb(t.fill, black, 0.15))),
        "portal-surface-brand-tile-pressed" => same_pair(pack_rgb(mix_srgb(t.fill, black, 0.30))),
        "portal-surface-control-toggled" => same_pair(pack_rgba(t.fill, ALPHA_22)),
        "portal-thumb-ring-selected" => ColorPair {
            light: pack_rgba(t.light, ALPHA_10),
            dark: pack_rgba(t.dark, ALPHA_25),
        },
        _ => return None,
    })
}

/// Built-in Portal theme skins matching `wings_tokens::generated::skins::SKIN_NAMES`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeSkin {
    /// Default Portal artwork skin.
    #[default]
    Portal,
    /// Neutral obsidian Noir skin.
    Noir,
    /// Neutral monochrome Mono skin.
    Mono,
    /// Any other theme, painted from its own colors ([`crate::CustomSkin`]).
    Custom,
}

impl ThemeSkin {
    /// All built-in theme skins in `SKIN_NAMES` order.
    pub const ALL: [Self; 3] = [Self::Portal, Self::Noir, Self::Mono];

    /// Canonical lowercase slug matching `wings_tokens::generated::skins::SKIN_NAMES`.
    /// A custom theme keeps its name beside the theme; here it reads as the default.
    pub const fn slug(&self) -> &'static str {
        match self {
            Self::Portal | Self::Custom => "portal",
            Self::Noir => skins::noir::NAME,
            Self::Mono => skins::mono::NAME,
        }
    }

    /// Parses a canonical lowercase skin slug.
    pub fn from_slug(s: &str) -> Option<Self> {
        match s {
            "portal" => Some(Self::Portal),
            "noir" => Some(Self::Noir),
            "mono" => Some(Self::Mono),
            _ => None,
        }
    }

    /// Human-readable display label for this skin.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Portal => "Portal",
            Self::Noir => "Noir",
            Self::Mono => "Mono",
            Self::Custom => "Custom",
        }
    }

    /// Returns `true` when this skin overrides the default Portal palette.
    pub const fn is_custom_skin(self) -> bool {
        match self {
            Self::Portal => false,
            Self::Noir => skins::noir::IS_CUSTOM_SKIN,
            Self::Mono => skins::mono::IS_CUSTOM_SKIN,
            Self::Custom => true,
        }
    }

    /// Advances to the next built-in skin in [`Self::ALL`] order.
    pub const fn cycle(self) -> Self {
        match self {
            Self::Portal => Self::Noir,
            Self::Noir => Self::Mono,
            Self::Mono | Self::Custom => Self::Portal,
        }
    }

    /// Alias for [`Self::cycle`].
    pub const fn next(self) -> Self {
        self.cycle()
    }

    /// Returns the static generated [`SkinPalette`] for custom skins.
    pub const fn palette(self) -> Option<&'static SkinPalette> {
        match self {
            Self::Portal | Self::Custom => None,
            Self::Noir => Some(&skins::noir::PALETTE),
            Self::Mono => Some(&skins::mono::PALETTE),
        }
    }

    /// Looks up a skin-overridden CSS color token (with or without `--`).
    pub(super) fn override_color(self, css_var: &str) -> Option<ColorPair> {
        if matches!(self, Self::Noir | Self::Mono) {
            skins::color(self.slug(), css_var)
        } else {
            None
        }
    }
}
