//! Shared Portal primitives: theme tokens, icon assets, controls, deferred
//! popovers/menus, hover cards, modal scrims, and toasts.

pub mod agent_sheet;
pub mod anim;
pub mod artwork;
pub mod assets;
pub mod backdrop;
pub mod controls;
pub mod custom_skin;
pub mod direction;
pub mod faces;
pub mod field_menu;
pub mod focus;
pub mod hover_card;
pub mod icon;
pub mod image_memory;
pub mod menu;
pub mod menu_nav;
pub mod one_line;
pub mod plugin_marks;
pub mod raster_guard;
pub mod reveal;
pub mod scale;
pub mod shortcuts;
pub mod text_focus;
pub mod theme;
pub mod theme_seeds;
pub mod tooltip;
pub mod tour_marks;
pub mod tracked_text;
pub mod window;
pub mod work;
pub mod z_order;

pub use assets::WingsAssets;
pub use backdrop::{Backdrop, Frost, Glass, GlassScope, WindowLook};
pub use one_line::{cut_line, folded, one_line};
pub use theme::{PortalAccent, Theme, ThemeMode, ThemeSkin};
pub use theme_seeds::CustomSkin;
pub use tracked_text::TrackedDisplayText;

use crate::scale::px;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Pixels, SharedString};

static CAPTURE_HIDE_CARET: AtomicBool = AtomicBool::new(false);

/// Suppresses painting the focused text caret during deterministic screenshot capture.
pub fn set_capture_hide_caret(hide: bool) {
    CAPTURE_HIDE_CARET.store(hide, Ordering::SeqCst);
}

/// Returns `true` when screenshot capture hides the focused text caret.
pub fn capture_hide_caret() -> bool {
    CAPTURE_HIDE_CARET.load(Ordering::SeqCst)
}

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-ui";

/// Returns a unit GPUI pixel length for verifying framework linkage.
pub fn unit_px() -> Pixels {
    px(1.0)
}

/// Returns the crate identifier as a static GPUI string.
pub fn crate_label() -> SharedString {
    SharedString::new_static(CRATE_NAME)
}

/// Returns the generated asset version tuple `(tokens, icons, i18n)`.
pub fn design_versions() -> (&'static str, &'static str, &'static str) {
    (
        wings_tokens::generated::GENERATED_VERSION,
        wings_icons::generated::GENERATED_VERSION,
        wings_i18n::generated::GENERATED_VERSION,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        CRATE_NAME, capture_hide_caret, crate_label, design_versions, set_capture_hide_caret,
        unit_px,
    };
    use gpui::px;

    #[test]
    fn gpui_and_design_stubs_wire_cleanly() {
        assert_eq!(unit_px(), px(1.0));
        assert_eq!(crate_label().as_ref(), CRATE_NAME);
        let (tokens, icons, i18n) = design_versions();
        assert!(!tokens.is_empty() && tokens != "uninitialized");
        assert_eq!(tokens, icons);
        assert_eq!(tokens, i18n);
    }

    #[test]
    fn capture_hide_caret_defaults_false_and_toggles() {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                set_capture_hide_caret(self.0);
            }
        }
        let _guard = Reset(capture_hide_caret());
        assert!(!capture_hide_caret());
        set_capture_hide_caret(true);
        assert!(capture_hide_caret());
        set_capture_hide_caret(false);
        assert!(!capture_hide_caret());
    }
}
