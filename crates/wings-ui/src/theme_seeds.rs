//! A theme's colors for the native surfaces: built-in, installed, contributed or pushed by an agent.
//!
//! Follows `apps/desktop/src/themes/context.tsx`: the chosen mode picks the theme's light or dark
//! palette, a theme with one palette gets a light one made from its accent, and the painted mode
//! comes from the background that results.

use wings_tokens::generated;
use wings_tokens::themes::{self, THEME_COLOR_COUNT, ThemeSeeds, seed};

use crate::custom_skin::{
    CustomAccentTokens, CustomSkinPalette, ensure_contrast, mix_srgb, naive_luminance,
    normalize_skin_hex, pack_rgb, readable_ink, rgb_from_packed,
};
use crate::theme::PortalAccent;

/// The light ink a solid primary fill is made to carry (`PRIMARY_SOLID_FOREGROUND`).
const PRIMARY_SOLID_INK: [u8; 3] = [0xfc; 3];
const PRIMARY_SOLID_CONTRAST: f64 = 4.5;
const DESKTOP_CONTRAST_STEP: f64 = 0.2;
/// Longest color string worth parsing.
const MAX_COLOR_BYTES: usize = 64;

/// One palette of a theme, ready to paint every design token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SkinSeeds {
    colors: [u32; THEME_COLOR_COUNT],
    scrollbar: u32,
    window: u32,
    dark: bool,
}

/// A theme's palettes for the light and the dark choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CustomSkin {
    pub light: SkinSeeds,
    pub dark: SkinSeeds,
}

const fn opaque(packed: u32) -> u32 {
    packed | 0xff
}

/// Gray with the same OKLab lightness as `rgb` (`oklch(from <rgb> l 0 h)`).
fn lightness_gray(rgb: [u8; 3]) -> u32 {
    let [r, g, b] = rgb.map(|v| {
        let c = f64::from(v) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    let linear = (0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s).powi(3);
    let gray = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    pack_rgb([(gray * 255.0).round().clamp(0.0, 255.0) as u8; 3])
}

fn accent_seed(accent: PortalAccent, index: usize) -> u32 {
    if let PortalAccent::Custom(rgb) = accent {
        let t = CustomAccentTokens::from_rgb(rgb);
        return pack_rgb(match index {
            seed::ACCENT_ON => t.on,
            seed::ACCENT_INK_LIGHT => t.light,
            seed::ACCENT_INK_DARK => t.dark,
            _ => t.fill,
        });
    }
    let name = match index {
        seed::ACCENT_ON => "portal-raw-accent-on",
        seed::ACCENT_INK_LIGHT => "portal-raw-accent-ink-light",
        seed::ACCENT_INK_DARK => "portal-raw-accent-ink-dark",
        _ => "portal-raw-accent",
    };
    generated::accent_color(name, accent.index()).map_or(0, |pair| pair.dark)
}

/// Collects `(seed, color)` pairs into the seed table.
fn table(entries: [(usize, [u8; 3]); THEME_COLOR_COUNT]) -> [u32; THEME_COLOR_COUNT] {
    let mut colors = [0; THEME_COLOR_COUNT];
    for (index, rgb) in entries {
        colors[index] = pack_rgb(rgb);
    }
    colors
}

impl SkinSeeds {
    fn new(mut colors: [u32; THEME_COLOR_COUNT], window: Option<u32>) -> Self {
        colors[seed::BACKGROUND] = opaque(colors[seed::BACKGROUND]);
        let background = colors[seed::BACKGROUND];
        let mut seeds = Self {
            colors,
            scrollbar: lightness_gray(rgb_from_packed(colors[seed::MIDGROUND])),
            window: background,
            dark: naive_luminance(rgb_from_packed(background)) <= 0.5,
        };
        seeds.window = window
            .or_else(|| seeds.token("ui-bg-chrome", PortalAccent::Blue))
            .map_or(background, opaque);
        seeds
    }

    /// Whether the palette paints a dark window.
    pub const fn is_dark(&self) -> bool {
        self.dark
    }

    /// The theme's own color at a [`seed`] index below [`THEME_COLOR_COUNT`].
    pub const fn color(&self, index: usize) -> u32 {
        self.colors[index]
    }

    /// Every own color as `0xRRGGBBAA`, in [`seed`] order, for saving.
    pub const fn colors(&self) -> &[u32; THEME_COLOR_COUNT] {
        &self.colors
    }

    /// The window canvas behind the rail and the band.
    pub const fn window(&self) -> u32 {
        self.window
    }

    /// Rebuilds a saved palette.
    pub fn from_saved(colors: [u32; THEME_COLOR_COUNT], window: u32) -> Self {
        Self::new(colors, Some(window))
    }

    /// Paints a design token (with or without `--`) as `0xRRGGBBAA`; `None` when the token has the
    /// same value in every theme.
    pub fn token(&self, name: &str, accent: PortalAccent) -> Option<u32> {
        let role = themes::role(self.dark, name.strip_prefix("--").unwrap_or(name))?;
        Some(role.paint(|index| match index {
            seed::SCROLLBAR => self.scrollbar,
            seed::WINDOW => self.window,
            i if i < THEME_COLOR_COUNT => self.colors[i],
            i => accent_seed(accent, i),
        }))
    }

    /// Reads a `DesktopThemeColors` record. `None` without a usable background, foreground and
    /// primary (`isValidTheme`). A missing or unreadable optional color falls back as `applyTheme`
    /// does, else to the closest color the theme does have.
    fn from_desktop<'a>(
        get: &impl Fn(&str) -> Option<&'a str>,
        window: Option<u32>,
    ) -> Option<Self> {
        let read = |key: &str, backdrop: [u8; 3]| {
            get(key)
                .filter(|raw| raw.len() <= MAX_COLOR_BYTES)
                .and_then(|raw| parse_theme_color(raw, backdrop))
        };
        let background = read("background", [0; 3])?;
        let foreground = read("foreground", background)?;
        let primary = read("primary", background)?;
        let pick = |key: &str, other: [u8; 3]| read(key, background).unwrap_or(other);
        let card = pick("card", background);
        let popover = pick("popover", card);
        let ring = pick("ring", primary);
        let midground = pick("midground", ring);
        let border = pick("border", mix_srgb(background, foreground, 0.16));
        let destructive = pick("destructive", [0xe2, 0x55, 0x63]);
        let muted = pick("muted", card);
        let on = |key: &str, fill: [u8; 3]| pick(key, readable_ink(fill));
        let colors = table([
            (seed::BACKGROUND, background),
            (seed::FOREGROUND, foreground),
            (seed::CARD, card),
            (seed::POPOVER, popover),
            (seed::PRIMARY, primary),
            (seed::PRIMARY_FOREGROUND, on("primaryForeground", primary)),
            (seed::SECONDARY, pick("secondary", muted)),
            (
                seed::SECONDARY_FOREGROUND,
                pick("secondaryForeground", foreground),
            ),
            (seed::ACCENT, pick("accent", muted)),
            (
                seed::ACCENT_FOREGROUND,
                pick("accentForeground", foreground),
            ),
            (seed::MUTED, muted),
            (seed::BORDER, border),
            (seed::INPUT, pick("input", border)),
            (seed::RING, ring),
            (seed::MIDGROUND, midground),
            (
                seed::MIDGROUND_FOREGROUND,
                on("midgroundForeground", midground),
            ),
            (seed::COMPOSER_RING, pick("composerRing", midground)),
            (seed::DESTRUCTIVE, destructive),
            (
                seed::DESTRUCTIVE_FOREGROUND,
                on("destructiveForeground", destructive),
            ),
            (
                seed::SIDEBAR_BACKGROUND,
                pick("sidebarBackground", background),
            ),
            (seed::SIDEBAR_BORDER, pick("sidebarBorder", border)),
            (seed::USER_BUBBLE, pick("userBubble", popover)),
            (seed::USER_BUBBLE_BORDER, pick("userBubbleBorder", border)),
            (seed::PRIMARY_SOLID, primary_solid(primary)),
        ]);
        Some(Self::new(colors, window))
    }

    /// `synthLightColors`: the light palette of a theme that only ships one.
    fn synthesized_light(&self) -> Self {
        let accent = rgb_from_packed(self.colors[seed::RING]);
        let midground = rgb_from_packed(self.colors[seed::MIDGROUND]);
        let (white, ink) = ([0xff; 3], [0x16; 3]);
        let soft = mix_srgb(white, accent, 0.1);
        let border = mix_srgb([0xec, 0xec, 0xef], accent, 0.14);
        let soft_ink = mix_srgb([0x2a; 3], accent, 0.34);
        let colors = table([
            (seed::BACKGROUND, white),
            (seed::FOREGROUND, ink),
            (seed::CARD, white),
            (seed::POPOVER, white),
            (seed::PRIMARY, accent),
            (seed::PRIMARY_FOREGROUND, readable_ink(accent)),
            (seed::SECONDARY, soft),
            (seed::SECONDARY_FOREGROUND, soft_ink),
            (seed::ACCENT, soft),
            (seed::ACCENT_FOREGROUND, soft_ink),
            (seed::MUTED, mix_srgb(white, accent, 0.06)),
            (seed::BORDER, border),
            (seed::INPUT, mix_srgb([0xe2, 0xe2, 0xe6], accent, 0.18)),
            (seed::RING, accent),
            (seed::MIDGROUND, midground),
            (seed::MIDGROUND_FOREGROUND, readable_ink(midground)),
            (seed::COMPOSER_RING, midground),
            (seed::DESTRUCTIVE, [0xb9, 0x4a, 0x3a]),
            (seed::DESTRUCTIVE_FOREGROUND, white),
            (seed::SIDEBAR_BACKGROUND, mix_srgb([0xfa; 3], accent, 0.05)),
            (seed::SIDEBAR_BORDER, border),
            (seed::USER_BUBBLE, soft),
            (seed::USER_BUBBLE_BORDER, border),
            (seed::PRIMARY_SOLID, primary_solid(accent)),
        ]);
        Self::new(colors, None)
    }
}

/// Deepens the primary until light ink reads on it (`--dt-primary-solid`).
fn primary_solid(primary: [u8; 3]) -> [u8; 3] {
    ensure_contrast(
        primary,
        PRIMARY_SOLID_INK,
        PRIMARY_SOLID_CONTRAST,
        DESKTOP_CONTRAST_STEP,
    )
}

/// Reads a hex or `rgb()`/`rgba()` color, flattening alpha over `backdrop`.
fn parse_theme_color(raw: &str, backdrop: [u8; 3]) -> Option<[u8; 3]> {
    let text = raw.trim();
    let Some((name, rest)) = text.split_once('(') else {
        return normalize_skin_hex(text, backdrop);
    };
    let name = name.trim();
    if !name.eq_ignore_ascii_case("rgb") && !name.eq_ignore_ascii_case("rgba") {
        return None;
    }
    let mut parts = rest
        .strip_suffix(')')?
        .split([',', '/', ' '])
        .filter(|part| !part.is_empty());
    let mut rgb = [0u8; 3];
    for slot in &mut rgb {
        let value: f64 = parts.next()?.parse().ok()?;
        *slot = value
            .is_finite()
            .then(|| value.round().clamp(0.0, 255.0) as u8)?;
    }
    let alpha = match parts.next() {
        None => 1.0,
        Some(part) => match part.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok()? / 100.0,
            None => part.parse::<f64>().ok()?,
        },
    };
    (parts.next().is_none() && alpha.is_finite())
        .then(|| mix_srgb(backdrop, rgb, alpha.clamp(0.0, 1.0)))
}

impl From<ThemeSeeds> for SkinSeeds {
    fn from(seeds: ThemeSeeds) -> Self {
        Self::new(seeds.colors, seeds.window)
    }
}

impl From<CustomSkinPalette> for SkinSeeds {
    fn from(p: CustomSkinPalette) -> Self {
        let colors = table(
            [
                (seed::BACKGROUND, p.background),
                (seed::FOREGROUND, p.foreground),
                (seed::CARD, p.card),
                (seed::POPOVER, p.popover),
                (seed::PRIMARY, p.primary),
                (seed::PRIMARY_FOREGROUND, p.primary_foreground),
                (seed::SECONDARY, p.secondary),
                (seed::SECONDARY_FOREGROUND, p.secondary_foreground),
                (seed::ACCENT, p.accent),
                (seed::ACCENT_FOREGROUND, p.accent_foreground),
                (seed::MUTED, p.muted),
                (seed::BORDER, p.border),
                (seed::INPUT, p.input),
                (seed::RING, p.ring),
                (seed::MIDGROUND, p.midground),
                (seed::MIDGROUND_FOREGROUND, p.midground_foreground),
                (seed::COMPOSER_RING, p.composer_ring),
                (seed::DESTRUCTIVE, p.destructive),
                (seed::DESTRUCTIVE_FOREGROUND, p.destructive_foreground),
                (seed::SIDEBAR_BACKGROUND, p.sidebar_background),
                (seed::SIDEBAR_BORDER, p.sidebar_border),
                (seed::USER_BUBBLE, p.user_bubble),
                (seed::USER_BUBBLE_BORDER, p.user_bubble_border),
                (
                    seed::PRIMARY_SOLID,
                    pack_rgb(primary_solid(rgb_from_packed(p.primary))),
                ),
            ]
            .map(|(index, packed)| (index, rgb_from_packed(packed))),
        );
        Self::new(colors, None)
    }
}

impl From<CustomSkinPalette> for CustomSkin {
    /// A pushed skin has one palette, used for both choices.
    fn from(palette: CustomSkinPalette) -> Self {
        let seeds = SkinSeeds::from(palette);
        Self {
            light: seeds,
            dark: seeds,
        }
    }
}

impl CustomSkin {
    /// A built-in theme other than Portal, by exact name.
    pub fn builtin(name: &str) -> Option<Self> {
        themes::builtin(name).map(|theme| Self {
            light: theme.light.into(),
            dark: theme.dark.into(),
        })
    }

    /// Reads an installed theme: `colors`, and `darkColors` when the theme has them. `base` names
    /// the theme an accent copy was made from, whose window color it keeps.
    pub fn from_desktop_theme<'a>(
        colors: impl Fn(&str) -> Option<&'a str>,
        dark_colors: Option<impl Fn(&str) -> Option<&'a str>>,
        base: Option<&str>,
    ) -> Option<Self> {
        let base = base.and_then(themes::builtin);
        let light_window = base.and_then(|theme| theme.light.window);
        let dark_window = base.and_then(|theme| theme.dark.window);
        let first = SkinSeeds::from_desktop(&colors, light_window)?;
        Some(match dark_colors {
            Some(dark) => Self {
                light: first,
                dark: SkinSeeds::from_desktop(&dark, dark_window)?,
            },
            None => Self {
                light: first.synthesized_light(),
                dark: first,
            },
        })
    }

    /// The palette for a light or dark choice.
    pub const fn pick(&self, dark: bool) -> &SkinSeeds {
        if dark { &self.dark } else { &self.light }
    }
}

#[cfg(test)]
#[path = "theme_seeds_tests.rs"]
mod tests;
