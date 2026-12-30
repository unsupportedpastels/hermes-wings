//! Native window chrome, nav rail, tabs, status bar, command palette, and toasts.

pub mod chip_menu;
pub mod command_palette;
pub mod command_rank;
mod command_shortcut;
pub mod context_compact_control;
pub mod context_usage_panel;
pub mod drop_sheet;
mod empty_menu;
pub mod frame;
mod frame_backdrop;
mod guidance_dialog;
pub mod model;
pub mod narrow;
pub mod nav_rail;
pub mod overlays;
pub mod plugin_contrib;
mod rail_handle;
pub mod rail_order;
mod rail_row;
pub mod rail_size;
mod resources_panel;
pub mod sash;
pub mod split_frame;
pub mod split_layout;
pub mod status_bar;
mod status_chip;
mod status_fit;
pub mod status_move;
pub mod status_order;
mod status_version;
pub mod switch_indicator;
pub mod tab_bar;
pub mod tab_drag;
mod tab_list;
mod tab_types;
mod toast_actions;
mod toast_deck;
pub mod window_controls;

pub use plugin_contrib::{
    MAX_PLUGIN_BADGE_CHARS, MAX_PLUGIN_CHROME_ITEMS, MAX_PLUGIN_ID_CHARS, MAX_PLUGIN_LABEL_CHARS,
    MAX_PLUGIN_ROUTE_CHARS, MAX_PLUGIN_TOOLTIP_CHARS, PluginNavItem, PluginStatusItem,
    PluginStatusSide, PluginTitlebarTool, sanitize_plugin_nav_items, sanitize_plugin_route,
    sanitize_plugin_status_items, sanitize_plugin_titlebar_tools, sort_by_order_then_id,
};

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-shell";

const PORTAL_CTA_ORIGIN: &str = "https://portal.nousresearch.com";
const PORTAL_CTA_HOST: &str = "portal.nousresearch.com";
const MAX_PORTAL_CTA_URL_LEN: usize = 2048;

/// Validates that `raw` targets strictly `https://portal.nousresearch.com`.
///
/// Accepts only the `https` scheme (case-insensitive), host
/// `portal.nousresearch.com` (case-insensitive, no trailing dot or subdomains),
/// either no port or the default `:443`, and an optional path, query, or
/// fragment. Rejects userinfo (`@`), control characters, whitespace,
/// backslashes, non-ASCII bytes, protocol-relative suffixes (`//`), and any
/// other scheme, returning `None` to fail closed.
pub fn validate_portal_cta_url(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > MAX_PORTAL_CTA_URL_LEN
        || !raw.bytes().all(|b| {
            b.is_ascii_graphic()
                && !matches!(
                    b,
                    b'\\' | b'"' | b'<' | b'>' | b'`' | b'^' | b'{' | b'|' | b'}'
                )
        })
    {
        return None;
    }
    let (scheme, after_scheme) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let split_at = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, suffix) = after_scheme.split_at(split_at);
    if authority.contains('@') || suffix.starts_with("//") {
        return None;
    }
    let host = match authority.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return None,
        None => authority,
    };
    if !host.eq_ignore_ascii_case(PORTAL_CTA_HOST) {
        return None;
    }
    if suffix.is_empty() {
        Some(format!("{PORTAL_CTA_ORIGIN}/"))
    } else if suffix.starts_with('/') {
        Some(format!("{PORTAL_CTA_ORIGIN}{suffix}"))
    } else {
        Some(format!("{PORTAL_CTA_ORIGIN}/{suffix}"))
    }
}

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
    fn shell_stub_wires_allowed_layers() {
        assert_eq!(wiring_summary(), (CRATE_NAME, "wings-protocol", "wings-ui"));
    }
}
