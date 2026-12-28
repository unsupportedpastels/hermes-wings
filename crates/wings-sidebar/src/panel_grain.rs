//! Grain of the sidebar panel (`portal-artwork.css:40-46`).

use std::sync::{Arc, OnceLock};
use wings_ui::scale::{design, px};

use gpui::{
    Bounds, Corners, Hsla, Image, ImageFormat, IntoElement, RenderImage, Styled, canvas, point,
    size,
};
use wings_ui::Theme;

use crate::avatar::orb::empty_svg_renderer;
use crate::view::{sidebar_background, sidebar_ground};

/// Main draws the 256 px tile at 128 px.
const TILE_PX: f32 = 128.0;
/// More tiles than this means a broken size, not a panel.
const MAX_TILES: usize = 400;

/// The decoded tile. It is decoded once and shares one atlas entry.
fn tile(theme: &Theme) -> Option<&'static Arc<RenderImage>> {
    static DARK: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    static LIGHT: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    if theme.skin().is_custom_skin() {
        return None;
    }
    let decode = |bytes: &'static [u8]| {
        let image = Image::from_bytes(ImageFormat::Webp, bytes.to_vec());
        image.to_image_data(empty_svg_renderer()).ok()
    };
    if theme.is_dark() {
        DARK.get_or_init(|| decode(include_bytes!("../assets/panel-noise-dark.webp")))
    } else {
        LIGHT.get_or_init(|| decode(include_bytes!("../assets/panel-noise-light.webp")))
    }
    .as_ref()
}

/// Top left corners of the tiles covering a `width` by `height` panel.
fn origins(width: f32, height: f32) -> impl Iterator<Item = (f32, f32)> {
    let steps = |length: f32| {
        std::iter::successors(Some(0.0_f32), |at| Some(at + TILE_PX))
            .take_while(move |at| *at < length)
    };
    steps(height)
        .flat_map(move |y| steps(width).map(move |x| (x, y)))
        .take(MAX_TILES)
}

/// The panel's color: without the grain's average when the grain itself is drawn on it.
pub(crate) fn ground(theme: &Theme) -> Hsla {
    match tile(theme) {
        Some(_) => sidebar_ground(theme),
        None => sidebar_background(theme),
    }
}

/// Whether [`layer`] paints the grain, so a fill must not add its average.
pub(crate) fn is_drawn(theme: &Theme) -> bool {
    tile(theme).is_some()
}

/// The grain, to paint under the panel's content.
pub fn layer(theme: &Theme) -> Option<impl IntoElement> {
    let tile = tile(theme)?;
    let paint = move |_, (), window: &mut gpui::Window, _: &mut gpui::App| {
        // The panel clips its content, so the clip is the area to cover.
        let bounds = window.content_mask().bounds;
        let (width, height) = (design(bounds.size.width), design(bounds.size.height));
        for (x, y) in origins(width, height) {
            let at = Bounds {
                origin: bounds.origin + point(px(x), px(y)),
                size: size(px(TILE_PX), px(TILE_PX)),
            };
            // A tile that fails to upload leaves the plain ground.
            let _ = window.paint_image(at, at, Corners::default(), Arc::clone(tile), 0, false);
        }
    };
    Some(canvas(|_, _, _| (), paint).flex_none().w_full().h_0())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_ui::ThemeMode;

    #[test]
    fn tiles_cover_the_panel_once() {
        let at: Vec<_> = origins(341.0, 852.0).collect();
        assert_eq!(at.len(), 3 * 7);
        assert_eq!((at[0], at[20]), ((0.0, 0.0), (256.0, 768.0)));
        assert_eq!(origins(f32::INFINITY, 1.0).count(), MAX_TILES);
        assert_eq!(origins(0.0, 852.0).count(), 0);
    }

    #[test]
    fn both_tiles_decode_and_replace_the_average_tint() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let theme = Theme::default().with_mode(mode);
            let image = tile(&theme).expect("tile");
            assert_eq!(image.size(0), size(256.into(), 256.into()));
            assert_ne!(ground(&theme), sidebar_background(&theme));
        }
    }
}
