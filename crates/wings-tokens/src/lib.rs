//! Generated Portal theme tokens and layout constants.

pub mod code_colors;
#[rustfmt::skip]
pub mod generated;
pub mod terminal;
pub mod themes;

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-tokens";

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, generated};

    #[test]
    fn generated_stub_exists() {
        assert_eq!(CRATE_NAME, "wings-tokens");
        assert!(!generated::GENERATED_VERSION.is_empty());
    }

    #[test]
    fn conversation_type_scale_is_the_portal_transcripts() {
        use generated::{font_size as f, line_height_px as l};

        // Computed styles inside main's `aui_thread-content` at the default chat text size.
        assert_eq!(f::CONVERSATION_TEXT_FONT_SIZE, 14.0);
        assert_eq!(f::CONVERSATION_TOOL_FONT_SIZE, 12.0);
        assert_eq!(f::CONVERSATION_CAPTION_FONT_SIZE, 12.0);
        assert_eq!(l::CONVERSATION_LINE_HEIGHT, 16.8);
        assert_eq!(l::CONVERSATION_CAPTION_LINE_HEIGHT, 16.0);
    }

    #[test]
    fn generated_skins_and_vanilla_ground_match_baseline() {
        use generated::{ColorPair, colors, skins};

        assert_eq!(skins::SKIN_NAMES, &["portal", "noir", "mono"]);
        assert_eq!(
            colors::PORTAL_ARTWORK_GROUND_VANILLA,
            ColorPair {
                light: 0x0606_0aff,
                dark: 0x0606_0aff,
            }
        );
        assert_eq!(colors::PORTAL_SURFACE_CANVAS.dark, 0x0a0a_1aff);
        assert_eq!(skins::palette("portal"), None);
        assert_eq!(skins::palette("unknown"), None);

        let noir = skins::palette("noir").expect("noir palette present");
        assert_eq!(noir.window.dark, 0x0000_00ff);
        assert_eq!(noir.window.light, 0xffff_ffff);
        assert_eq!(noir.canvas, noir.window);
        assert_eq!(noir.background.dark, 0x0909_0bff);
        assert_eq!(noir.sidebar.dark, 0x0909_0bff);
        assert_eq!(noir.stage.dark, 0x0909_0bff);
        assert_eq!(noir.card.dark, 0x1010_10ff);
        assert_eq!(noir.popover.dark, 0x1414_16ff);
        assert_eq!(noir.surface_tint.dark, 0x0000_0000);
        assert_eq!(noir.surface_tint.light, 0x0000_0000);
        assert_eq!(
            skins::color("noir", "--portal-surface-tint"),
            Some(ColorPair {
                light: 0x0000_0000,
                dark: 0x0000_0000,
            })
        );
        assert_eq!(
            skins::color("noir", "portal-surface-canvas"),
            Some(noir.window)
        );
        assert_eq!(
            skins::color("portal", "portal-surface-tint"),
            Some(colors::PORTAL_SURFACE_TINT)
        );
        assert_eq!(skins::color("unknown", "portal-surface-tint"), None);

        let mono = skins::palette("mono").expect("mono palette present");
        assert_eq!(mono.background.dark, 0x0e0e_0eff);
        assert_eq!(mono.background.light, 0xffff_ffff);
        assert_eq!(mono.sidebar.dark, 0x0a0a_0aff);
        assert_eq!(mono.card.dark, 0x1414_14ff);
        assert_eq!(mono.popover.dark, 0x1818_18ff);
        assert_eq!(mono.surface_tint.dark, 0x0000_0000);
        assert_eq!(mono.surface_tint.light, 0x0000_0000);
        assert_eq!(
            skins::color("mono", "--portal-surface-canvas"),
            Some(mono.window)
        );
        assert_eq!(skins::noir::OVERRIDES.len(), skins::noir::OVERRIDE_COUNT);
        assert_eq!(skins::mono::OVERRIDES.len(), skins::mono::OVERRIDE_COUNT);
    }
}
