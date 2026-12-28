//! Which background artwork a window paints, where it sits, and how it mixes with its ground
//! (`apps/desktop/src/app/redesign/artwork.ts` and `portal-artwork.css`).
//!
//! GPUI has no blend modes, so [`bake`] works out the CSS `background-blend-mode` stack once per
//! plate and theme. The result is opaque and only needs scaling at paint time.

use std::borrow::Cow;
use std::sync::Arc;

use gpui::{AssetSource, Hsla, Image, ImageFormat, RenderImage, Rgba, SharedString, SvgRenderer};
use wings_icons::artwork as plates;
use wings_tokens::generated::{ColorPair, colors};

use crate::theme::{PortalAccent, Theme, ThemeMode};

/// The artworks, in the order rotating launches walk them (`ARTWORKS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Artwork {
    Ascend,
    Cathedral,
    Forest,
    Angel,
    Sword,
    Throne,
    Lattice,
    Wing,
    Karborn,
    Vanilla,
}

/// The saved setting (`hermes.desktop.portalArtwork.v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArtworkChoice {
    #[default]
    None,
    /// The next artwork at every launch.
    Rotate,
    One(Artwork),
}

impl ArtworkChoice {
    /// Reads the saved text; a missing or unknown value paints no artwork.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("rotate") => Self::Rotate,
            Some(name) => Artwork::parse(name).map_or(Self::None, Self::One),
            None => Self::None,
        }
    }
}

/// Where a plate lies on Figma's 1270x870 frame: `x`, `y`, `w`, `h`, the shift beside a docked
/// sidebar, and whether it repeats across.
struct Placement(f32, f32, f32, f32, f32, bool);

/// A plate's place in the window, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) repeat_x: bool,
}

/// Window width from which main counts a sidebar as docked (`breakpoints.ts`).
pub(crate) const WIDE_MIN_WIDTH: f32 = 1024.0;
const FRAME: (f32, f32) = (1280.0, 880.0);
const FRAME_CENTER: (f32, f32) = (635.0, 435.0);

impl Artwork {
    pub const ALL: [Self; 10] = [
        Self::Ascend,
        Self::Cathedral,
        Self::Forest,
        Self::Angel,
        Self::Sword,
        Self::Throne,
        Self::Lattice,
        Self::Wing,
        Self::Karborn,
        Self::Vanilla,
    ];

    /// The saved name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ascend => "ascend",
            Self::Cathedral => "cathedral",
            Self::Forest => "forest",
            Self::Angel => "angel",
            Self::Sword => "sword",
            Self::Throne => "throne",
            Self::Lattice => "lattice",
            Self::Wing => "wing",
            Self::Karborn => "karborn",
            Self::Vanilla => "vanilla",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|art| art.name() == name)
    }

    /// Light mode draws two of them.
    const fn drawn_in(self, mode: ThemeMode) -> bool {
        mode.is_dark() || matches!(self, Self::Ascend | Self::Vanilla)
    }

    /// The first artwork after `previous` that `mode` draws.
    pub fn next(previous: Option<Self>, mode: ThemeMode) -> Self {
        let after = previous.map_or(0, |art| art as usize + 1);
        let cycle = Self::ALL.into_iter().cycle().skip(after);
        cycle
            .take(Self::ALL.len())
            .find(|art| art.drawn_in(mode))
            .unwrap_or(Self::Ascend)
    }

    /// What `mode` paints for this pick: the same artwork when it draws it, else the next.
    pub fn for_mode(self, mode: ThemeMode) -> Self {
        if self.drawn_in(mode) {
            self
        } else {
            Self::next(Some(self), mode)
        }
    }

    const fn webp(self) -> &'static [u8] {
        match self {
            Self::Ascend => plates::ASCEND,
            Self::Cathedral => plates::CATHEDRAL,
            Self::Forest => plates::FOREST,
            Self::Angel => plates::ANGEL,
            Self::Sword => plates::SWORD,
            Self::Throne => plates::THRONE,
            Self::Lattice => plates::LATTICE,
            Self::Wing => plates::WING,
            Self::Karborn => plates::KARBORN,
            Self::Vanilla => plates::WING_GHOST,
        }
    }

    /// The window color under the artwork.
    pub(crate) const fn ground(self, mode: ThemeMode) -> ColorPair {
        match (mode, self) {
            (ThemeMode::Light, _) => colors::PORTAL_ARTWORK_GROUND_LIGHT,
            (_, Self::Vanilla) => colors::PORTAL_ARTWORK_GROUND_VANILLA,
            (_, Self::Wing) => colors::PORTAL_ARTWORK_GROUND_WING,
            (_, Self::Karborn) => colors::PORTAL_ARTWORK_GROUND_KARBORN,
            _ => colors::PORTAL_ARTWORK_GROUND_PHOTO,
        }
    }

    const fn placement(self) -> Placement {
        match self {
            Self::Ascend => Placement(10.21, -60.02, 1296.33, 990.11, 151.73, true),
            Self::Angel => Placement(-226.77, -60.53, 1557.1, 990.63, 166.43, false),
            Self::Wing => Placement(-169.09, -307.08, 1548.18, 1548.18, 0.0, false),
            Self::Karborn => Placement(45.02, -6.0, 1179.95, 882.0, 0.0, false),
            Self::Vanilla => Placement(78.25, -121.76, 1113.51, 1113.51, 0.0, false),
            Self::Throne => Placement(-5.0, -165.0, 1280.0, 1280.0, 0.0, false),
            Self::Cathedral | Self::Forest | Self::Sword | Self::Lattice => {
                Placement(-5.0, -205.0, 1280.0, 1280.0, 0.0, false)
            }
        }
    }

    /// Where the plate lies in a window: Figma's frame, centered and scaled to cover it.
    pub(crate) fn placed(self, width: f32, height: f32) -> Placed {
        let Placement(x, y, w, h, shift, repeat_x) = self.placement();
        let unit = (width / FRAME.0).max(height / FRAME.1);
        let shift = if width >= WIDE_MIN_WIDTH { shift } else { 0.0 };
        Placed {
            x: width / 2.0 + (x + shift - FRAME_CENTER.0) * unit,
            y: height / 2.0 + (y - FRAME_CENTER.1) * unit,
            w: w * unit,
            h: h * unit,
            repeat_x,
        }
    }
}

/// CSS blend modes the artwork stack uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Blend {
    Normal,
    Difference,
    Hue,
    Lighten,
    Saturation,
    Screen,
}

type Rgb = [f32; 3];

fn luminosity([r, g, b]: Rgb) -> f32 {
    0.3 * r + 0.59 * g + 0.11 * b
}

fn saturation(c: Rgb) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

/// Shifts `c` to luminosity `l`, pulling channels back into range.
fn set_luminosity(c: Rgb, l: f32) -> Rgb {
    let shift = l - luminosity(c);
    let c = c.map(|v| v + shift);
    let l = luminosity(c);
    let (min, max) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if min < 0.0 {
        c.map(|v| l + (v - l) * l / (l - min))
    } else if max > 1.0 {
        c.map(|v| l + (v - l) * (1.0 - l) / (max - l))
    } else {
        c
    }
}

fn set_saturation(c: Rgb, s: f32) -> Rgb {
    let (min, range) = (c[0].min(c[1]).min(c[2]), saturation(c));
    if range <= 0.0 {
        return [0.0; 3];
    }
    c.map(|v| (v - min) * s / range)
}

impl Blend {
    fn mix(self, under: Rgb, over: Rgb) -> Rgb {
        let each = |f: fn(f32, f32) -> f32| {
            [
                f(under[0], over[0]),
                f(under[1], over[1]),
                f(under[2], over[2]),
            ]
        };
        match self {
            Self::Normal => over,
            Self::Difference => each(|u, o| (u - o).abs()),
            Self::Lighten => each(f32::max),
            Self::Screen => each(|u, o| u + o - u * o),
            Self::Hue => set_luminosity(set_saturation(over, saturation(under)), luminosity(under)),
            Self::Saturation => {
                set_luminosity(set_saturation(under, saturation(over)), luminosity(under))
            }
        }
    }

    /// Lays `over` at `alpha` on the opaque `under`.
    pub(crate) fn lay(self, under: Rgb, over: Rgb, alpha: f32) -> Rgb {
        if alpha <= 0.0 {
            return under;
        }
        let mixed = self.mix(under, over);
        [0, 1, 2].map(|i| under[i] + (mixed[i] - under[i]) * alpha)
    }
}

/// A plate's blend stack: its ground, how the image mixes with it, and the flat layers over it,
/// bottom first.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Recipe {
    ground: Rgb,
    image: Blend,
    over: Vec<(Blend, Rgb, f32)>,
}

fn rgb(color: Hsla) -> Rgb {
    let c = Rgba::from(color);
    [c.r, c.g, c.b]
}

impl Recipe {
    pub(crate) fn new(art: Artwork, theme: &Theme) -> Self {
        let ground = rgb(theme.color(art.ground(theme.mode)));
        let gray = rgb(theme.color(colors::PORTAL_RAW_GRAY));
        let accent = |name, fallback| rgb(theme.accent_color(name, fallback));
        if theme.mode.is_light() {
            let ink = "portal-raw-accent-ink-light";
            let over = match art {
                Artwork::Vanilla => vec![(Blend::Normal, ground, 0.951)],
                _ => vec![
                    (Blend::Normal, gray, 0.08),
                    (Blend::Saturation, gray, 1.0),
                    (
                        Blend::Lighten,
                        accent(ink, colors::PORTAL_RAW_ACCENT_INK_LIGHT),
                        1.0,
                    ),
                ],
            };
            return Self {
                ground,
                image: Blend::Difference,
                over,
            };
        }
        let mut over = Vec::new();
        // Another accent swaps the plates' blue for its own, softened.
        let engraving = matches!(art, Artwork::Vanilla | Artwork::Karborn);
        if theme.accent != PortalAccent::Blue && !engraving {
            let ink = accent("portal-raw-accent", colors::PORTAL_RAW_ACCENT);
            over.push((Blend::Hue, ink, 1.0));
            over.push((Blend::Saturation, gray, 0.3));
        }
        match art {
            Artwork::Vanilla => over.push((Blend::Normal, ground, 0.902)),
            Artwork::Angel => over.push((Blend::Normal, ground, 0.3)),
            _ => {}
        }
        let image = match art {
            Artwork::Karborn => Blend::Screen,
            _ => Blend::Normal,
        };
        Self {
            ground,
            image,
            over,
        }
    }

    /// The color one plate pixel ends up as.
    pub(crate) fn pixel(&self, color: Rgb, alpha: f32) -> Rgb {
        let base = self.image.lay(self.ground, color, alpha);
        let layers = self.over.iter();
        layers.fold(base, |under, (blend, color, alpha)| {
            blend.lay(under, *color, *alpha)
        })
    }
}

struct NoAssets;

impl AssetSource for NoAssets {
    fn load(&self, _path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

fn svg_renderer() -> SvgRenderer {
    SvgRenderer::new(Arc::new(NoAssets))
}

/// Decodes a bundled WebP and maps every pixel (color and alpha, `0..=1`) to an opaque color.
/// A full plate takes a while, so it belongs on a background thread.
pub fn bake(webp: &[u8], pixel: impl Fn([f32; 3], f32) -> [f32; 3]) -> Option<Arc<RenderImage>> {
    let decoded = Image::from_bytes(ImageFormat::Webp, webp.to_vec())
        .to_image_data(svg_renderer())
        .ok()?;
    let size = decoded.size(0);
    let bgra = decoded.as_bytes(0)?;
    let mut ppm = format!("P6\n{} {}\n255\n", size.width.0, size.height.0).into_bytes();
    ppm.reserve(bgra.len() / 4 * 3);
    let unit = |v: u8| f32::from(v) / 255.0;
    // Neighbors in these plates often repeat, so the last answer is worth keeping.
    let mut last = None;
    for texel in bgra.as_chunks::<4>().0 {
        let out = match last {
            Some((seen, out)) if seen == *texel => out,
            _ => {
                let color = [unit(texel[2]), unit(texel[1]), unit(texel[0])];
                pixel(color, unit(texel[3])).map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            }
        };
        last = Some((*texel, out));
        ppm.extend_from_slice(&out);
    }
    drop(decoded);
    Image::from_bytes(ImageFormat::Pnm, ppm)
        .to_image_data(svg_renderer())
        .ok()
}

/// Decodes and blends `art` for the theme `recipe` was made from.
pub(crate) fn bake_plate(art: Artwork, recipe: &Recipe) -> Option<Arc<RenderImage>> {
    bake(art.webp(), |color, alpha| recipe.pixel(color, alpha))
}

#[cfg(test)]
#[path = "artwork_tests.rs"]
mod tests;
