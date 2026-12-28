//! The sidebar's fill when background artwork or window glass lies behind it.

use gpui::Hsla;
use wings_tokens::generated::colors;
use wings_ui::Theme;
use wings_ui::backdrop::over;

use crate::view::{PORTAL_DARK_PANEL_GRAIN_ALPHA, PORTAL_LIGHT_PANEL_GRAIN_ALPHA};

/// The panel's veil and grain, both see-through, over a backdrop; the flat panel color otherwise.
/// Over glass the veil goes and only the grain stays (`portal-artwork.css`, "Window Glass").
pub fn panel_background(theme: &Theme) -> Hsla {
    if !theme.has_backdrop() {
        return crate::panel_grain::ground(theme);
    }
    let glass = theme.glass().is_some();
    let veil = theme.sidebar_panel_background();
    if theme.skin().is_custom_skin() || theme.has_custom_skin() {
        return if glass { theme.transparent() } else { veil };
    }
    if crate::panel_grain::is_drawn(theme) {
        return if glass { theme.transparent() } else { veil };
    }
    let (ink, alpha) = if theme.is_dark() {
        (colors::PORTAL_RAW_PURE_WHITE, PORTAL_DARK_PANEL_GRAIN_ALPHA)
    } else {
        (
            colors::PORTAL_RAW_FLOATING_DARK,
            PORTAL_LIGHT_PANEL_GRAIN_ALPHA,
        )
    };
    let grain = theme.color(ink).opacity(alpha);
    if glass { grain } else { over(veil, grain) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wings_ui::artwork::Artwork;
    use wings_ui::{Backdrop, Glass, WindowLook};

    #[test]
    fn panel_lets_a_backdrop_through_and_is_solid_without_one() {
        for theme in [Theme::dark(), Theme::light()] {
            assert_eq!(panel_background(&theme), crate::panel_grain::ground(&theme));
            let art = theme.with_backdrop(Backdrop {
                artwork: Some(Artwork::Ascend),
                ..Backdrop::NONE
            });
            let look = WindowLook {
                glass: Some(Glass {
                    tint: 29,
                    ..Glass::default()
                }),
                fade: 0,
            };
            let glazed = theme.with_backdrop(Backdrop {
                dark: look,
                light: look,
                ..Backdrop::NONE
            });
            assert!(panel_background(&art).a < 1.0);
            assert!(panel_background(&glazed).a < 0.1);
        }
    }
}
