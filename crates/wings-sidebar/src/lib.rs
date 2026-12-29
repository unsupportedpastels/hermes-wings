//! Native sidebar: agents, project folders, pinned rows, nested branch threads, and live statuses.

pub mod agents;
mod avatar;
pub mod chat_list;
mod chat_list_view;
mod context_menu;
mod damaged_notice;
mod density;
pub mod filter;
mod filter_menu;
pub mod fleet_state;
pub mod group_chat_section;
pub mod hidden_tray;
pub mod model;
pub mod owner_collisions;
mod panel_grain;
mod panel_ground;
mod pinned_extras;
mod project_drag;
pub mod project_model;
mod project_rollup;
mod project_rows;
mod query;
pub mod row_gestures;
mod row_tags;
pub mod rows;
mod scroll_focus;
pub mod sidebar_layout;
pub mod sidebar_order;
pub mod sidebar_states;
pub mod state;
pub mod style;
pub mod subagent_popover;
pub mod switcher;
mod tip;
pub mod usage_card;
pub mod view;
pub mod waiting;
mod windowed;

pub use context_menu::project_menu::is_focused as is_project_menu_focused;
pub use panel_grain::layer as panel_grain_layer;
pub use panel_ground::panel_background;
pub use rows::row_meta::set_time_tooltip_formatter;
pub use style::{SidebarStyle, SidebarStyleMetrics};
pub use view::new_session_keys::{
    dismiss_picker as dismiss_new_session_picker, focus_search_toggle,
    is_picker_open as is_new_session_picker_open, is_search_toggle_focused,
};
pub use view::{render_sidebar_with_groups, render_sidebar_with_overlays};

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-sidebar";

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
    fn sidebar_stub_wires_allowed_layers() {
        assert_eq!(wiring_summary(), (CRATE_NAME, "wings-protocol", "wings-ui"));
    }
}
