//! Shared GPUI `deferred(...).with_priority(...)` z-order ladder matching the
//! Hermes Desktop `--z-*` overlay tokens and nested dialog offsets.
//!
//! GPUI sorts deferred draws by ascending `priority: usize` (higher paints and
//! hit-tests on top), so sparse values map directly with room for future rungs
//! without renumbering.

use gpui::{Deferred, IntoElement, deferred};
use wings_tokens::generated::z_index;

/// Floating chat-stage overlay (e.g. `ChatIdentityChip`, `--portal-layer-stage-overlay: 20`).
/// Sits above the top window-drag strip and below pane resize sashes and popovers.
pub const STAGE_OVERLAY: usize = z_index::PORTAL_LAYER_STAGE_OVERLAY as usize;

/// Transparent dismiss backdrop beneath popovers, menus, and hover cards
/// (`POPOVER - 1` = 54, above `PORTAL_LAYER_NAV_RESIZE` and below [`POPOVER`]).
pub const POPOVER_BACKDROP: usize = POPOVER - 1;

/// Floating popover, menu, and hover card layer (`--portal-layer-popover: 55`).
pub const POPOVER: usize = z_index::PORTAL_LAYER_POPOVER as usize;

/// Modal backdrop scrim (`--z-modal-backdrop: 120`).
pub const MODAL: usize = z_index::Z_MODAL_BACKDROP as usize;

/// Alias for [`MODAL`], matching `--z-modal-backdrop: 120`.
pub const MODAL_BACKDROP: usize = MODAL;

/// Modal dialog content (`--z-modal: 130`).
pub const MODAL_CONTENT: usize = z_index::Z_MODAL as usize;

/// Nested dialog backdrop (`MODAL_CONTENT + 1`).
pub const LIGHTBOX_BACKDROP: usize = MODAL_CONTENT + 1;

/// Nested dialog or image lightbox content (`MODAL_CONTENT + 2`).
/// Above `MODAL` and `MODAL_CONTENT` so the viewer's scrim dims a parent detail modal too.
pub const LIGHTBOX: usize = MODAL_CONTENT + 2;

/// Select, dropdown, or popover opened from inside a modal or settings view
/// (`--z-modal-popover: 140`).
pub const MODAL_POPOVER: usize = z_index::Z_MODAL_POPOVER as usize;

/// Overlays that must clear any open modal or lightbox, such as command-palette
/// backdrops and fan menus (`--z-over-modal: 200`).
pub const OVER_MODAL: usize = z_index::Z_OVER_MODAL as usize;

/// Command palette content above the lightbox scrim (`--z-over-modal-content: 210`).
pub const OVER_MODAL_CONTENT: usize = z_index::Z_OVER_MODAL_CONTENT as usize;

/// Toasts and tooltips rendered above [`OVER_MODAL_CONTENT`] (`OVER_MODAL_CONTENT + 1` = 211).
pub const TOAST: usize = OVER_MODAL_CONTENT + 1;

/// Switcher backdrop (`--z-switcher-backdrop: 219`).
pub const SWITCHER_BACKDROP: usize = z_index::Z_SWITCHER_BACKDROP as usize;

/// Switcher surface (`--z-switcher: 220`).
pub const SWITCHER: usize = z_index::Z_SWITCHER as usize;

/// Connecting overlay (`--z-connecting: 1200`).
pub const CONNECTING: usize = z_index::Z_CONNECTING as usize;

/// Onboarding overlay (`--z-onboarding: 1300`).
pub const ONBOARDING: usize = z_index::Z_ONBOARDING as usize;

/// Popover rendered above the onboarding overlay (`--z-onboarding-popover: 1310`).
pub const ONBOARDING_POPOVER: usize = z_index::Z_ONBOARDING_POPOVER as usize;

/// Setup overlay (`--z-setup: 1400`).
pub const SETUP: usize = z_index::Z_SETUP as usize;

/// Shared text-field right-click context menu above dialogs, palette, and setup (`SETUP + 1`).
pub const FIELD_MENU: usize = SETUP + 1;

/// Crash recovery overlay (`--z-crash: 1500`).
pub const CRASH: usize = z_index::Z_CRASH as usize;

/// Self-drawn window caption controls (`--z-window-controls: 1600`).
/// Always reachable over every modal and blocking surface.
pub const WINDOW_CONTROLS: usize = z_index::Z_WINDOW_CONTROLS as usize;

/// Wraps `element` in a GPUI [`Deferred`] draw with an explicit z-order `priority`.
///
/// Pass one of the layer constants defined in this module so every floating
/// overlay gets an explicit stacking priority rather than defaulting to `0`.
pub fn deferred_layer(element: impl IntoElement, priority: usize) -> Deferred {
    deferred(element).with_priority(priority)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LADDER: [(&str, usize, usize); 15] = [
        ("MODAL", MODAL, 120),
        ("MODAL_CONTENT", MODAL_CONTENT, 130),
        ("LIGHTBOX_BACKDROP", LIGHTBOX_BACKDROP, 131),
        ("LIGHTBOX", LIGHTBOX, 132),
        ("MODAL_POPOVER", MODAL_POPOVER, 140),
        ("OVER_MODAL", OVER_MODAL, 200),
        ("OVER_MODAL_CONTENT", OVER_MODAL_CONTENT, 210),
        ("SWITCHER_BACKDROP", SWITCHER_BACKDROP, 219),
        ("SWITCHER", SWITCHER, 220),
        ("CONNECTING", CONNECTING, 1200),
        ("ONBOARDING", ONBOARDING, 1300),
        ("ONBOARDING_POPOVER", ONBOARDING_POPOVER, 1310),
        ("SETUP", SETUP, 1400),
        ("CRASH", CRASH, 1500),
        ("WINDOW_CONTROLS", WINDOW_CONTROLS, 1600),
    ];

    #[test]
    fn z_order_ladder_matches_expected_tokens() {
        for (name, actual, expected) in LADDER {
            assert_eq!(actual, expected, "{name} value drifted");
        }
    }

    #[test]
    fn z_order_rungs_are_strictly_monotonic() {
        assert!(
            LADDER[0].1 > 0,
            "lowest rung must sit above default priority 0"
        );
        for pair in LADDER.windows(2) {
            assert!(
                pair[0].1 < pair[1].1,
                "expected {} ({}) < {} ({})",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1,
            );
        }
    }

    #[test]
    fn deferred_layer_wraps_element_as_deferred() {
        let layer: Deferred = deferred_layer(gpui::Empty, MODAL_POPOVER);
        let _any = layer.into_any_element();
    }

    #[test]
    fn portal_overlay_aliases_match_generated_tokens() {
        assert_eq!(STAGE_OVERLAY, z_index::PORTAL_LAYER_STAGE_OVERLAY as usize);
        assert_eq!(POPOVER, z_index::PORTAL_LAYER_POPOVER as usize);
        const {
            assert!(STAGE_OVERLAY > 1);
            assert!(STAGE_OVERLAY < z_index::PORTAL_LAYER_NAV_RESIZE as usize);
            assert!(STAGE_OVERLAY < POPOVER);
            assert!(POPOVER > 0 && POPOVER < MODAL);
        }
        assert_eq!(MODAL_BACKDROP, MODAL);
        assert_eq!(POPOVER_BACKDROP, POPOVER - 1);
        assert_eq!(TOAST, OVER_MODAL_CONTENT + 1);
        const {
            assert!(POPOVER_BACKDROP == 54);
            assert!(POPOVER_BACKDROP > z_index::PORTAL_LAYER_NAV_RESIZE as usize);
            assert!(POPOVER_BACKDROP < POPOVER);
            assert!(OVER_MODAL < OVER_MODAL_CONTENT);
            assert!(OVER_MODAL_CONTENT < TOAST);
            assert!(TOAST < SWITCHER_BACKDROP);
        }
    }

    #[test]
    fn all_z_order_rungs_match_positive_generated_tokens() {
        let pairs: [(&str, usize, i32); 15] = [
            (
                "STAGE_OVERLAY",
                STAGE_OVERLAY,
                z_index::PORTAL_LAYER_STAGE_OVERLAY,
            ),
            ("POPOVER", POPOVER, z_index::PORTAL_LAYER_POPOVER),
            ("MODAL", MODAL, z_index::Z_MODAL_BACKDROP),
            ("MODAL_CONTENT", MODAL_CONTENT, z_index::Z_MODAL),
            ("MODAL_POPOVER", MODAL_POPOVER, z_index::Z_MODAL_POPOVER),
            ("OVER_MODAL", OVER_MODAL, z_index::Z_OVER_MODAL),
            (
                "OVER_MODAL_CONTENT",
                OVER_MODAL_CONTENT,
                z_index::Z_OVER_MODAL_CONTENT,
            ),
            (
                "SWITCHER_BACKDROP",
                SWITCHER_BACKDROP,
                z_index::Z_SWITCHER_BACKDROP,
            ),
            ("SWITCHER", SWITCHER, z_index::Z_SWITCHER),
            ("CONNECTING", CONNECTING, z_index::Z_CONNECTING),
            ("ONBOARDING", ONBOARDING, z_index::Z_ONBOARDING),
            (
                "ONBOARDING_POPOVER",
                ONBOARDING_POPOVER,
                z_index::Z_ONBOARDING_POPOVER,
            ),
            ("SETUP", SETUP, z_index::Z_SETUP),
            ("CRASH", CRASH, z_index::Z_CRASH),
            (
                "WINDOW_CONTROLS",
                WINDOW_CONTROLS,
                z_index::Z_WINDOW_CONTROLS,
            ),
        ];
        for (name, constant, token) in pairs {
            assert!(token > 0, "{name} generated token must be positive");
            assert_eq!(
                constant,
                usize::try_from(token).expect("positive z-index fits usize"),
                "{name} must stay aligned with generated z_index"
            );
        }
        const {
            assert!(MODAL_POPOVER < OVER_MODAL);
            assert!(OVER_MODAL < OVER_MODAL_CONTENT);
            assert!(OVER_MODAL_CONTENT < SWITCHER_BACKDROP);
        }
        let _backdrop = deferred_layer(gpui::Empty, OVER_MODAL).into_any_element();
        let _content = deferred_layer(gpui::Empty, OVER_MODAL_CONTENT).into_any_element();
    }
}
