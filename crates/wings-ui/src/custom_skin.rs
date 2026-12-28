//! Custom Portal accent and custom skin color derivation matching Hermes Desktop
//! (`6ecdb1f5`: `apps/desktop/src/store/portal-accent.ts`,
//! `apps/shared/src/color.ts`, `apps/desktop/src/themes/color.ts`, and
//! `apps/desktop/src/themes/skin.ts`).
//!
//! Every calculation operates in pure sRGB `f64` with zero `unsafe` and zero
//! lint suppressions.

use gpui::{Hsla, Rgba};
use wings_tokens::generated::colors;

use crate::theme::{hsla_from_u32, rgba_from_u32};

pub(crate) const fn rgb_from_packed(packed: u32) -> [u8; 3] {
    let [r, g, b, _] = packed.to_be_bytes();
    [r, g, b]
}

const BLACK: [u8; 3] = rgb_from_packed(colors::PORTAL_RAW_BLACK.dark);
const PURE_WHITE: [u8; 3] = rgb_from_packed(colors::PORTAL_RAW_PURE_WHITE.dark);
const LIGHT_SELECTION_BASE: [u8; 3] = rgb_from_packed(colors::PORTAL_RAW_WHITE.light);
const DARK_SELECTION_BASE: [u8; 3] = rgb_from_packed(colors::PORTAL_RAW_NAVY.dark);

// Fallback sRGB triples from `apps/desktop/src/themes/{color,skin}.ts`.
const DESKTOP_INK_DARK: [u8; 3] = [0x16, 0x16, 0x16];
const SKIN_DARK_BG: [u8; 3] = [0x14, 0x14, 0x14];
const SKIN_LIGHT_BG: [u8; 3] = [0xf7, 0xf7, 0xf8];
const SKIN_DARK_FG: [u8; 3] = [0xe6, 0xe6, 0xe6];
const SKIN_DESTRUCTIVE: [u8; 3] = [0xe2, 0x55, 0x63];

const LIGHT_SELECTION_MIX: f64 = 0.12;
const DARK_SELECTION_MIX: f64 = 0.25;
const CUSTOM_ACCENT_MIN_CONTRAST: f64 = 5.0;
const CUSTOM_ACCENT_STEP: f64 = 0.05;
const SKIN_ACCENT_MIN_CONTRAST: f64 = 4.5;
const DEFAULT_CONTRAST_STEP: f64 = 0.2;
const MIN_CONTRAST_STEP: f64 = 0.001;
const CONTRAST_LOOP_LIMIT: f64 = 1.0001;
const MAX_SKIN_NAME_BYTES: usize = 128;

/// Packs an opaque sRGB triple into `0xRRGGBB_FF`.
pub const fn pack_rgb([r, g, b]: [u8; 3]) -> u32 {
    u32::from_be_bytes([r, g, b, 0xff])
}

/// Packs an sRGB triple and explicit alpha byte into `0xRRGGBBAA`.
pub const fn pack_rgba([r, g, b]: [u8; 3], alpha: u8) -> u32 {
    u32::from_be_bytes([r, g, b, alpha])
}

/// Converts an opaque sRGB triple into a GPUI [`Rgba`] matching `gpui::rgb`.
pub fn rgb_to_rgba(rgb: [u8; 3]) -> Rgba {
    rgba_from_u32(pack_rgb(rgb))
}

/// Converts an opaque sRGB triple into a GPUI [`Hsla`] using `wings-ui` rules.
pub fn rgb_to_hsla(rgb: [u8; 3]) -> Hsla {
    hsla_from_u32(pack_rgb(rgb))
}

/// Formats an sRGB triple as lowercase `#rrggbb`.
pub fn format_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Returns `true` iff `s` matches Desktop's `isCustomAccent` (`/^#[\da-f]{6}$/i`).
/// Rejects 3/8-digit hex, missing `#`, whitespace, non-ASCII, and lengths != 7.
pub fn is_custom_accent(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    Some((hex_nibble(hi)? << 4) | hex_nibble(lo)?)
}

/// Parses a strict 7-byte `#rrggbb` custom accent hex string into `[r, g, b]`.
pub fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let b = s.as_bytes();
    if b.len() != 7 || b[0] != b'#' {
        return None;
    }
    Some([
        hex_byte(b[1], b[2])?,
        hex_byte(b[3], b[4])?,
        hex_byte(b[5], b[6])?,
    ])
}

/// Validates a strict 7-byte `#rrggbb` hex string and returns it lowercased.
/// Rejects 3-digit `#fff`, 8-digit `#ffffffff`, missing `#`, non-ASCII,
/// whitespace, and strings longer than 7 bytes.
pub fn normalize_hex(s: &str) -> Option<String> {
    parse_hex_rgb(s).map(format_hex)
}

fn clamp_channel(value: f64) -> u8 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else if value >= 255.0 {
        255
    } else {
        value.round() as u8
    }
}

/// Normalizes a theme/skin CSS hex token (`#rgb`, `#rgba`, `#rrggbb`, or
/// `#rrggbbaa`, optional leading `#`, whitespace and `\u{FEFF}` trimmed) and
/// composites alpha over `backdrop`, matching `themes/color.ts::normalizeHex`.
pub fn normalize_skin_hex(input: &str, backdrop: [u8; 3]) -> Option<[u8; 3]> {
    let trimmed = input.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    let b = trimmed.strip_prefix('#').unwrap_or(trimmed).as_bytes();
    let (rgb, alpha) = match b.len() {
        3 | 4 => (
            [
                hex_byte(b[0], b[0])?,
                hex_byte(b[1], b[1])?,
                hex_byte(b[2], b[2])?,
            ],
            if b.len() == 4 {
                Some(hex_byte(b[3], b[3])?)
            } else {
                None
            },
        ),
        6 | 8 => (
            [
                hex_byte(b[0], b[1])?,
                hex_byte(b[2], b[3])?,
                hex_byte(b[4], b[5])?,
            ],
            if b.len() == 8 {
                Some(hex_byte(b[6], b[7])?)
            } else {
                None
            },
        ),
        _ => return None,
    };
    Some(match alpha {
        Some(a) => mix_srgb(backdrop, rgb, f64::from(a) / 255.0),
        None => rgb,
    })
}

/// Validates and trims a custom skin name from `skin.changed` payloads,
/// rejecting empty names, names over 128 UTF-8 bytes, and control characters.
pub fn validate_skin_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= MAX_SKIN_NAME_BYTES
        && !trimmed.chars().any(char::is_control);
    valid.then_some(trimmed)
}

/// Linearly interpolates `a` toward `b` in gamma-encoded sRGB by `t`, matching
/// `apps/shared/src/color.ts::mix`.
pub fn mix_srgb(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    [
        clamp_channel(f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * t),
        clamp_channel(f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * t),
        clamp_channel(f64::from(a[2]) + (f64::from(b[2]) - f64::from(a[2])) * t),
    ]
}

fn channel_luminance(value: u8) -> f64 {
    let n = f64::from(value) / 255.0;
    if n <= 0.03928 {
        n / 12.92
    } else {
        ((n + 0.055) / 1.055).powf(2.4)
    }
}

/// Computes WCAG relative luminance in `[0.0, 1.0]` (`shared/src/color.ts`).
pub fn relative_luminance([r, g, b]: [u8; 3]) -> f64 {
    0.2126 * channel_luminance(r) + 0.7152 * channel_luminance(g) + 0.0722 * channel_luminance(b)
}

/// Computes naive non-linear luminance in `[0.0, 1.0]` used solely for
/// light/dark skin bucketing (`apps/desktop/src/themes/color.ts::luminance`).
pub fn naive_luminance([r, g, b]: [u8; 3]) -> f64 {
    0.2126 * (f64::from(r) / 255.0)
        + 0.7152 * (f64::from(g) / 255.0)
        + 0.0722 * (f64::from(b) / 255.0)
}

/// Computes the WCAG contrast ratio in `[1.0, 21.0]` (`shared/src/color.ts`).
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Selects the candidate in `inks` with highest WCAG contrast against `bg`.
/// Ties go to the later candidate; empty slice returns pure white.
pub fn readable_on(bg: [u8; 3], inks: &[[u8; 3]]) -> [u8; 3] {
    let Some(&last) = inks.last() else {
        return PURE_WHITE;
    };
    let (mut best, mut best_ratio) = (last, -1.0_f64);
    for &ink in inks {
        let ratio = contrast_ratio(bg, ink);
        if ratio >= best_ratio {
            best = ink;
            best_ratio = ratio;
        }
    }
    best
}

/// Picks pure black or pure white with better contrast on `bg` (ties to white).
pub fn readable_on_bw(bg: [u8; 3]) -> [u8; 3] {
    readable_on(bg, &[BLACK, PURE_WHITE])
}

/// Picks desktop near-black (`0x161616`) or pure white with better contrast on
/// `bg` (ties to white), matching `themes/color.ts::readableInk`.
pub fn readable_ink(bg: [u8; 3]) -> [u8; 3] {
    readable_on(bg, &[DESKTOP_INK_DARK, PURE_WHITE])
}

/// Step-mixes `color` toward the pole opposite `bg` (white when
/// `relative_luminance(bg) < 0.5`, else black) until `contrast_ratio >= min`,
/// matching `apps/shared/src/color.ts::ensureContrast`.
///
/// Re-mixes from the original `color` with accumulating `amount += rung` while
/// `amount <= 1.0001`. Non-finite or `< 0.001` steps use `0.2`; `> 1.0` clamps.
pub fn ensure_contrast(color: [u8; 3], bg: [u8; 3], min: f64, step: f64) -> [u8; 3] {
    let bg_luminance = relative_luminance(bg);
    if contrast_ratio(color, bg) >= min {
        return color;
    }
    let pole = if bg_luminance < 0.5 {
        PURE_WHITE
    } else {
        BLACK
    };
    let rung = if step.is_finite() && step >= MIN_CONTRAST_STEP {
        step.min(1.0)
    } else {
        DEFAULT_CONTRAST_STEP
    };
    let (mut best, mut amount) = (color, rung);
    while amount <= CONTRAST_LOOP_LIMIT {
        best = mix_srgb(color, pole, amount.min(1.0));
        if contrast_ratio(best, bg) >= min {
            return best;
        }
        amount += rung;
    }
    best
}

/// Computed `--portal-custom-{fill,on,light,dark}` sRGB tokens for a custom
/// Portal accent (`apps/desktop/src/store/portal-accent.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CustomAccentTokens {
    /// Raw custom accent fill (`--portal-custom-fill`).
    pub fill: [u8; 3],
    /// Readable black or white ink on `fill` (`--portal-custom-on`).
    pub on: [u8; 3],
    /// Brand ink clearing 5:1 on light selection tint (`--portal-custom-light`).
    pub light: [u8; 3],
    /// Brand ink clearing 5:1 on dark selection tint (`--portal-custom-dark`).
    pub dark: [u8; 3],
}

impl CustomAccentTokens {
    /// Computes all four custom accent tokens from an sRGB fill triple.
    pub fn from_rgb(fill: [u8; 3]) -> Self {
        let on = readable_on_bw(fill);
        let light_sel = mix_srgb(LIGHT_SELECTION_BASE, fill, LIGHT_SELECTION_MIX);
        let dark_sel = mix_srgb(DARK_SELECTION_BASE, fill, DARK_SELECTION_MIX);
        let light = ensure_contrast(
            fill,
            light_sel,
            CUSTOM_ACCENT_MIN_CONTRAST,
            CUSTOM_ACCENT_STEP,
        );
        let dark = ensure_contrast(
            fill,
            dark_sel,
            CUSTOM_ACCENT_MIN_CONTRAST,
            CUSTOM_ACCENT_STEP,
        );
        Self {
            fill,
            on,
            light,
            dark,
        }
    }

    /// Parses a strict `#rrggbb` string and computes its four accent tokens.
    pub fn from_hex(s: &str) -> Option<Self> {
        parse_hex_rgb(s).map(Self::from_rgb)
    }

    /// Converts [`Self::fill`] into GPUI [`Hsla`].
    pub fn fill_hsla(self) -> Hsla {
        rgb_to_hsla(self.fill)
    }
    /// Converts [`Self::on`] into GPUI [`Hsla`].
    pub fn on_hsla(self) -> Hsla {
        rgb_to_hsla(self.on)
    }
    /// Converts [`Self::light`] into GPUI [`Hsla`].
    pub fn light_hsla(self) -> Hsla {
        rgb_to_hsla(self.light)
    }
    /// Converts [`Self::dark`] into GPUI [`Hsla`].
    pub fn dark_hsla(self) -> Hsla {
        rgb_to_hsla(self.dark)
    }
    /// Converts [`Self::fill`] into GPUI [`Rgba`].
    pub fn fill_rgba(self) -> Rgba {
        rgb_to_rgba(self.fill)
    }
    /// Converts [`Self::on`] into GPUI [`Rgba`].
    pub fn on_rgba(self) -> Rgba {
        rgb_to_rgba(self.on)
    }
    /// Converts [`Self::light`] into GPUI [`Rgba`].
    pub fn light_rgba(self) -> Rgba {
        rgb_to_rgba(self.light)
    }
    /// Converts [`Self::dark`] into GPUI [`Rgba`].
    pub fn dark_rgba(self) -> Rgba {
        rgb_to_rgba(self.dark)
    }
}

/// Single-mode custom skin palette derived by `skinToDesktopTheme`
/// (`apps/desktop/src/themes/skin.ts`), stored as packed `0xRRGGBBAA` integers
/// so `Theme` remains `Copy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CustomSkinPalette {
    /// Whether the skin buckets as dark (`naive_luminance(background) < 0.4`).
    pub is_dark: bool,
    /// Primary stage and page background.
    pub background: u32,
    /// Primary text foreground.
    pub foreground: u32,
    /// Card surface fill.
    pub card: u32,
    /// Card text foreground.
    pub card_foreground: u32,
    /// Muted surface fill.
    pub muted: u32,
    /// Muted text foreground.
    pub muted_foreground: u32,
    /// Popover and elevated surface fill.
    pub popover: u32,
    /// Popover text foreground.
    pub popover_foreground: u32,
    /// Contrast-checked primary accent fill.
    pub primary: u32,
    /// Readable ink on `primary`.
    pub primary_foreground: u32,
    /// Secondary tinted surface.
    pub secondary: u32,
    /// Text foreground on `secondary`.
    pub secondary_foreground: u32,
    /// Soft accent surface tint.
    pub accent: u32,
    /// Text foreground on `accent`.
    pub accent_foreground: u32,
    /// Default hairline/edge border.
    pub border: u32,
    /// Form input surface fill.
    pub input: u32,
    /// Focus ring color.
    pub ring: u32,
    /// Midground accent fill.
    pub midground: u32,
    /// Readable ink on `midground`.
    pub midground_foreground: u32,
    /// Composer focus ring color.
    pub composer_ring: u32,
    /// Destructive/error color.
    pub destructive: u32,
    /// Readable ink on `destructive`.
    pub destructive_foreground: u32,
    /// Sidebar background fill.
    pub sidebar_background: u32,
    /// Sidebar edge border.
    pub sidebar_border: u32,
    /// User message bubble fill.
    pub user_bubble: u32,
    /// User message bubble border.
    pub user_bubble_border: u32,
}

fn pick_seed<'a, F: Fn(&str) -> Option<&'a str>>(
    get: &F,
    keys: &[&str],
    backdrop: [u8; 3],
) -> Option<[u8; 3]> {
    keys.iter()
        .find_map(|k| get(k).and_then(|v| normalize_skin_hex(v, backdrop)))
}

impl CustomSkinPalette {
    /// Derives a complete single-mode palette from a `skin.changed` color map
    /// lookup, matching `apps/desktop/src/themes/skin.ts::skinToDesktopTheme`.
    /// Queries only the 14 known seed keys; unknown keys and CSS are ignored.
    pub fn from_lookup<'a, F: Fn(&str) -> Option<&'a str>>(get: F) -> Self {
        let seeded_bg = pick_seed(&get, &["background", "status_bar_bg"], BLACK);
        let fg_seed = pick_seed(
            &get,
            &["ui_text", "banner_text", "status_bar_text"],
            seeded_bg.unwrap_or(BLACK),
        );
        let bg_rgb = seeded_bg.unwrap_or(if fg_seed.is_some_and(|f| naive_luminance(f) > 0.5) {
            SKIN_DARK_BG
        } else {
            SKIN_LIGHT_BG
        });
        let is_dark = naive_luminance(bg_rgb) < 0.4;
        let fg_rgb = fg_seed.unwrap_or(if is_dark {
            SKIN_DARK_FG
        } else {
            DESKTOP_INK_DARK
        });
        let pick_t = |d, l| if is_dark { d } else { l };
        let accent_seed = pick_seed(
            &get,
            &["ui_accent", "banner_accent", "banner_title"],
            bg_rgb,
        )
        .unwrap_or_else(|| mix_srgb(fg_rgb, bg_rgb, 0.55));
        let sidebar = mix_srgb(bg_rgb, fg_rgb, pick_t(0.02, 0.012));
        let pri_rgb = ensure_contrast(
            accent_seed,
            sidebar,
            SKIN_ACCENT_MIN_CONTRAST,
            DEFAULT_CONTRAST_STEP,
        );
        let border_rgb = pick_seed(&get, &["ui_border", "banner_border"], bg_rgb)
            .unwrap_or_else(|| mix_srgb(bg_rgb, fg_rgb, pick_t(0.16, 0.14)));
        let muted_fg = pick_seed(&get, &["banner_dim", "session_border"], bg_rgb)
            .unwrap_or_else(|| mix_srgb(fg_rgb, bg_rgb, 0.45));
        let dest_rgb = pick_seed(&get, &["ui_error"], bg_rgb).unwrap_or(SKIN_DESTRUCTIVE);
        let input_rgb = pick_seed(&get, &["completion_menu_bg"], bg_rgb)
            .unwrap_or_else(|| mix_srgb(bg_rgb, fg_rgb, pick_t(0.10, 0.06)));
        let (bg, fg, pri, pri_fg, brd) = (
            pack_rgb(bg_rgb),
            pack_rgb(fg_rgb),
            pack_rgb(pri_rgb),
            pack_rgb(readable_ink(pri_rgb)),
            pack_rgb(border_rgb),
        );
        Self {
            is_dark,
            background: bg,
            foreground: fg,
            card: pack_rgb(mix_srgb(bg_rgb, fg_rgb, pick_t(0.04, 0.025))),
            card_foreground: fg,
            muted: pack_rgb(mix_srgb(bg_rgb, fg_rgb, pick_t(0.06, 0.04))),
            muted_foreground: pack_rgb(muted_fg),
            popover: pack_rgb(mix_srgb(bg_rgb, fg_rgb, pick_t(0.08, 0.05))),
            popover_foreground: fg,
            primary: pri,
            primary_foreground: pri_fg,
            secondary: pack_rgb(mix_srgb(pri_rgb, bg_rgb, pick_t(0.72, 0.86))),
            secondary_foreground: fg,
            accent: pack_rgb(mix_srgb(pri_rgb, bg_rgb, pick_t(0.82, 0.88))),
            accent_foreground: fg,
            border: brd,
            input: pack_rgb(input_rgb),
            ring: pri,
            midground: pri,
            midground_foreground: pri_fg,
            composer_ring: pri,
            destructive: pack_rgb(dest_rgb),
            destructive_foreground: pack_rgb(readable_ink(dest_rgb)),
            sidebar_background: pack_rgb(sidebar),
            sidebar_border: brd,
            user_bubble: pack_rgb(mix_srgb(bg_rgb, pri_rgb, pick_t(0.18, 0.12))),
            user_bubble_border: brd,
        }
    }

    /// Returns whether the rendered shell mode is dark
    /// (`naive_luminance(background) <= 0.5`), matching
    /// `apps/desktop/src/themes/context.tsx::renderedModeFor`.
    pub fn rendered_is_dark(&self) -> bool {
        naive_luminance(rgb_from_packed(self.background)) <= 0.5
    }
}

#[cfg(test)]
#[path = "custom_skin_tests.rs"]
mod tests;
