//! Native overview: compact right panel, needs-you prompts, capability-gated screen, routines, chat-scoped items.

pub mod group;
pub mod model;
pub mod more_menu;
pub mod needs_you;
mod routine_row;
pub mod screen_thumb;
pub mod sections;
pub mod view;

pub use sections::orb::render_agent_orb_sized;

#[cfg(test)]
mod sections_tests;

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-overview";

/// Returns the crate identifier and its wired protocol/design layer markers.
pub fn wiring_summary() -> (&'static str, &'static str, &'static str) {
    let _ = (
        wings_tokens::CRATE_NAME,
        wings_icons::CRATE_NAME,
        wings_i18n::CRATE_NAME,
    );
    (CRATE_NAME, wings_protocol::CRATE_NAME, wings_ui::CRATE_NAME)
}

#[cfg(test)]
mod one_line_rows_tests;

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, wiring_summary};

    #[test]
    fn overview_stub_wires_allowed_layers() {
        assert_eq!(wiring_summary(), (CRATE_NAME, "wings-protocol", "wings-ui"));
    }
}
