//! Built-in Hermes Desktop themes and the recipe that turns any theme's colors into design tokens.

#[rustfmt::skip]
pub mod generated;

/// Number of colors a theme brings itself.
pub const THEME_COLOR_COUNT: usize = 24;

/// Index of each seed color, matching `SEEDS` in `tools/gen_themes.py`.
pub mod seed {
    pub const BACKGROUND: usize = 0;
    pub const FOREGROUND: usize = 1;
    pub const CARD: usize = 2;
    pub const POPOVER: usize = 3;
    pub const PRIMARY: usize = 4;
    pub const PRIMARY_FOREGROUND: usize = 5;
    pub const SECONDARY: usize = 6;
    pub const SECONDARY_FOREGROUND: usize = 7;
    pub const ACCENT: usize = 8;
    pub const ACCENT_FOREGROUND: usize = 9;
    pub const MUTED: usize = 10;
    pub const BORDER: usize = 11;
    pub const INPUT: usize = 12;
    pub const RING: usize = 13;
    pub const MIDGROUND: usize = 14;
    pub const MIDGROUND_FOREGROUND: usize = 15;
    pub const COMPOSER_RING: usize = 16;
    pub const DESTRUCTIVE: usize = 17;
    pub const DESTRUCTIVE_FOREGROUND: usize = 18;
    pub const SIDEBAR_BACKGROUND: usize = 19;
    pub const SIDEBAR_BORDER: usize = 20;
    pub const USER_BUBBLE: usize = 21;
    pub const USER_BUBBLE_BORDER: usize = 22;
    pub const PRIMARY_SOLID: usize = 23;
    /// Gray of the midground's lightness (`--dt-scrollbar-thumb`).
    pub const SCROLLBAR: usize = 24;
    /// Window canvas behind the rail and the band.
    pub const WINDOW: usize = 25;
    /// The Portal accent: fill, ink on the fill, ink on light, ink on dark.
    pub const ACCENT_FILL: usize = 26;
    pub const ACCENT_ON: usize = 27;
    pub const ACCENT_INK_LIGHT: usize = 28;
    pub const ACCENT_INK_DARK: usize = 29;
}

/// A theme's own colors (`0xRRGGBBAA`) for one choice of light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSeeds {
    /// Colors in [`seed`] order.
    pub colors: [u32; THEME_COLOR_COUNT],
    /// Window canvas the theme sets itself; the chrome color otherwise.
    pub window: Option<u32>,
}

/// A built-in theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinTheme {
    pub name: &'static str,
    pub label: &'static str,
    pub light: ThemeSeeds,
    pub dark: ThemeSeeds,
}

/// A design token as a weighted sum of seeds, premultiplied by alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Role {
    pub base: [f64; 4],
    pub mix: &'static [(usize, f64)],
}

/// Rounding slack so exact halves land where the stylesheet's own arithmetic puts them.
const ROUND_SLACK: f64 = 1e-7;

impl Role {
    /// Paints the token as `0xRRGGBBAA`, asking `seed` for each color it uses.
    pub fn paint(&self, seed: impl Fn(usize) -> u32) -> u32 {
        let mut sum = self.base;
        for &(index, weight) in self.mix {
            let [r, g, b, a] = seed(index).to_be_bytes().map(|v| f64::from(v) / 255.0);
            for (slot, value) in sum.iter_mut().zip([r * a, g * a, b * a, a]) {
                *slot += weight * value;
            }
        }
        let [r, g, b, a] = sum;
        if a <= 1e-9 {
            return 0;
        }
        let byte = |v: f64| (v * 255.0 + 0.5 + ROUND_SLACK).clamp(0.0, 255.0) as u8;
        u32::from_be_bytes([byte(r / a), byte(g / a), byte(b / a), byte(a)])
    }
}

/// The token's recipe in a theme that paints dark or light; `None` when every theme shares the
/// default Portal value.
pub fn role(dark: bool, name: &str) -> Option<&'static Role> {
    let table = if dark {
        generated::ROLES_DARK
    } else {
        generated::ROLES_LIGHT
    };
    let index = table.binary_search_by(|(key, _)| (*key).cmp(name)).ok()?;
    Some(&table[index].1)
}

/// Looks up a built-in theme (other than Portal) by its exact name.
pub fn builtin(name: &str) -> Option<&'static BuiltinTheme> {
    generated::THEMES.iter().find(|theme| theme.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::skins;

    #[test]
    fn tables_are_sorted_and_use_known_seeds() {
        for table in [generated::ROLES_LIGHT, generated::ROLES_DARK] {
            assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
            let mut used = table.iter().flat_map(|(_, r)| r.mix);
            assert!(used.all(|(i, _)| *i <= seed::ACCENT_INK_DARK));
        }
        let names: Vec<_> = generated::THEMES.iter().map(|t| t.name).collect();
        let want = "nous github catppuccin everforest solarized nous-alt classic midnight ember \
                    mono noir slate cyberpunk";
        assert_eq!(names.join(" "), want);
    }

    /// The recipe reproduces the two palettes that are also resolved token by token.
    #[test]
    fn recipe_matches_the_resolved_noir_and_mono_palettes() {
        let tokens = [
            "portal-surface-canvas",
            "portal-surface-stage",
            "portal-surface-card",
            "portal-sidebar-background",
            "portal-text-secondary",
            "portal-stroke-field",
            "portal-surface-row-hover",
            "color-primary",
        ];
        for name in ["noir", "mono"] {
            let theme = builtin(name).expect("built-in");
            for (dark, seeds) in [(false, theme.light), (true, theme.dark)] {
                let chrome = role(dark, "ui-bg-chrome")
                    .expect("chrome")
                    .paint(|i| seeds.colors[i]);
                let own = |i: usize| match i {
                    seed::WINDOW => seeds.window.unwrap_or(chrome),
                    _ => seeds.colors[i],
                };
                for token in tokens {
                    let pair = skins::color(name, token).expect("resolved token");
                    let want = if dark { pair.dark } else { pair.light };
                    let got = role(dark, token).expect("recipe").paint(own);
                    assert_eq!(got, want, "{name} dark={dark} {token}: {got:08x}");
                }
            }
        }
    }
}
