//! Interface scale and chat text size for native views.
//!
//! # The rule
//! A plain `f32` in a native view is always in *design units* (Hermes Desktop's CSS pixels at
//! 100%), and a [`Pixels`] value is always in *window units*. Cross between them only here:
//!
//! - [`px`] turns a design number into window pixels. Import it instead of `gpui::px`.
//! - [`design`] turns a measured [`Pixels`] back into a design number. Use it instead of
//!   `f32::from(pixels)`.
//! - [`chat_px`] is [`px`] for text sizes and line heights that follow the chat text size.
//!
//! # Why this and not something else
//! GPUI `0.3.0` has no content-scale call outside its test feature, and `Window::set_rem_size`
//! reaches only `rems(..)` lengths, while these views (including custom elements that need
//! [`Pixels`]) are written in fixed pixels. Scaling only the outward conversion would scale a
//! measured size twice as soon as it was combined with a constant; converting in both
//! directions keeps all `f32` arithmetic in one unit, so layout code reads the same at any scale.
//!
//! Views are built on the main thread only, so both factors are thread-local. The app sets them
//! before the first paint and on every change, then refreshes each window. Row caches key on
//! [`cache_key`], so one change drops them once and an unchanged frame keeps them.

use std::cell::Cell;

use crate::direction::{self, TextDirection};
use crate::faces;
use gpui::{Pixels, Window};

/// Chat text size preset, in percent, at which the conversation draws at its design sizes.
pub const DEFAULT_CHAT_TEXT_PERCENT: u16 = 110;
/// Chat text size presets offered by Hermes Desktop, in percent.
pub const CHAT_TEXT_PERCENTS: [u16; 6] = [90, 100, 110, 125, 150, 175];

thread_local! {
    static INTERFACE: Cell<f32> = const { Cell::new(1.0) };
    static CHAT_PERCENT: Cell<u16> = const { Cell::new(DEFAULT_CHAT_TEXT_PERCENT) };
}

/// Current interface scale (`1.0` = 100%).
pub fn interface_scale() -> f32 {
    INTERFACE.with(Cell::get)
}

/// Sets the interface scale, returning `true` when it changed. Unusable factors become `1.0`.
pub fn set_interface_scale(factor: f32) -> bool {
    let next = if factor.is_finite() && factor > 0.0 {
        factor
    } else {
        1.0
    };
    INTERFACE.with(|c| c.replace(next)) != next
}

/// Current chat text size preset, in percent.
pub fn chat_text_percent() -> u16 {
    CHAT_PERCENT.with(Cell::get)
}

/// Sets the chat text size preset, returning `true` when it changed. A value that is not one of
/// [`CHAT_TEXT_PERCENTS`] becomes [`DEFAULT_CHAT_TEXT_PERCENT`], as Hermes Desktop does.
pub fn set_chat_text_percent(percent: u16) -> bool {
    let next = if CHAT_TEXT_PERCENTS.contains(&percent) {
        percent
    } else {
        DEFAULT_CHAT_TEXT_PERCENT
    };
    CHAT_PERCENT.with(|c| c.replace(next)) != next
}

/// Chat text factor relative to the default preset (`1.0` at 110%).
pub fn chat_text_scale() -> f32 {
    f32::from(chat_text_percent()) / f32::from(DEFAULT_CHAT_TEXT_PERCENT)
}

/// Converts design units to window pixels at the current interface scale.
pub fn px(value: f32) -> Pixels {
    gpui::px(value * interface_scale())
}

/// Converts measured window pixels back to design units.
pub fn design(value: Pixels) -> f32 {
    f32::from(value) / interface_scale()
}

/// Scales a conversation text size or line height, still in design units.
pub fn chat(value: f32) -> f32 {
    value * chat_text_scale()
}

/// [`px`] for conversation text sizes and line heights.
pub fn chat_px(value: f32) -> Pixels {
    px(chat(value))
}

/// Device pixels per design unit, for snapping a design number to the screen's pixel grid. Code
/// that snaps [`Pixels`] directly keeps using `Window::scale_factor`.
pub fn device_scale(window: &Window) -> f32 {
    window.scale_factor() * interface_scale()
}

/// Identifies the current sizes, font and direction; equal keys mean cached measurements are
/// still valid.
pub fn cache_key() -> (u32, u16, u32, TextDirection) {
    let (font, direction) = (faces::generation(), direction::chosen());
    let interface = interface_scale().to_bits();
    (interface, chat_text_percent(), font, direction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_factors_draw_at_design_size() {
        assert_eq!(px(14.0), gpui::px(14.0));
        assert_eq!(chat_px(14.0), gpui::px(14.0));
        assert_eq!(design(gpui::px(14.0)), 14.0);
    }

    #[test]
    fn measured_sizes_mixed_with_constants_scale_once() {
        set_interface_scale(1.5);
        let viewport = gpui::px(1500.0);
        assert_eq!(px(design(viewport) - 100.0), gpui::px(1350.0));
        set_interface_scale(1.0);
    }

    #[test]
    fn chat_size_follows_presets_and_rejects_others() {
        assert!(set_chat_text_percent(175));
        assert!((f32::from(chat_px(14.0)) - 14.0 * 175.0 / 110.0).abs() < 1e-4);
        assert_eq!(px(14.0), gpui::px(14.0));
        assert!(set_chat_text_percent(42));
        assert_eq!(chat_text_percent(), DEFAULT_CHAT_TEXT_PERCENT);
        assert!(!set_chat_text_percent(110));
    }

    #[test]
    fn unusable_interface_scale_falls_back() {
        for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            set_interface_scale(bad);
            assert_eq!(interface_scale(), 1.0);
        }
    }

    #[test]
    fn cache_key_changes_with_every_setting() {
        faces::set_chosen(Some("Inter".into()));
        let font = cache_key();
        faces::set_chosen(None);
        direction::set_chosen(TextDirection::Rtl);
        let rtl = cache_key();
        direction::set_chosen(TextDirection::Auto);
        let base = cache_key();
        assert!(font != base && rtl != base);
        set_interface_scale(1.25);
        let scaled = cache_key();
        set_interface_scale(1.0);
        set_chat_text_percent(90);
        let chat = cache_key();
        set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
        assert!(base != scaled && base != chat && base == cache_key());
    }
}
