//! Native transcript: virtualized rows, markdown, tool rows, clarify cards, hover cards, lightbox.

mod approval_card;
mod approval_dialog;
pub mod approval_facts_view;
mod approval_jobs;
pub mod approval_state;
pub mod artifact;
pub mod cards;
pub mod chat_cards;
pub mod clarify_slot;
mod clock;
pub mod confirm_dialog;
pub mod connection_card;
pub mod delegate_card;
pub mod directives;
pub mod embed_state;
pub mod error_card_model;
pub mod error_copy;
mod fade_text;
mod far_blocks;
pub mod file_card;
pub mod file_colors;
pub mod file_markdown;
pub mod find;
pub mod fork_mark;
mod growing;
pub mod hover;
mod image_save;
pub mod image_slots;
mod link_card_parts;
pub mod link_cards;
pub mod link_visibility;
pub mod markdown;
mod markdown_render;
pub mod math;
pub mod media_player;
pub mod mention;
pub mod mermaid;
mod message_actions;
pub mod messages;
pub mod model;
pub mod picture;
pub mod preview_widget_card;
mod prompt_bar;
pub mod prompt_editor;
mod raw_html;
pub mod reply_header;
mod row_facts;
mod row_state;
pub mod saved_job;
mod scheduled_report_view;
pub mod scrollbar;
pub mod selection;
mod selection_overlay;
pub mod selection_panel;
mod selection_text;
pub mod spoken_line;
pub(crate) mod syntax;
pub mod text_effect;
pub mod timeline;
pub mod timeline_data;
mod tool_item;
pub mod turn_facts;
mod turn_layout;
mod turn_work;
pub mod url_embed_card;
pub mod user_refs;
mod user_text;
pub mod view;
pub mod wait_status;
mod wait_tail;
mod widgets;
pub mod windowing;
mod work_runs;

pub use approval_dialog::render_always_dialog;
pub use clarify_slot::{ClarifyInputSlot, render_transcript_with_clarify_input};
pub use delegate_card::{DelegateCardRow, DelegateCardStatus, render_delegate_cards};
pub use find::{FindAction, FindMatch, FindState, MAX_FIND_MATCHES, render_find_bar};
pub use hover::{
    ChipBoundsMap, HOVER_HIDE_GRACE_MS, HOVER_OPEN_DELAY_MS, HoverController, anchor_for_chip,
};
pub use link_card_parts::format_short_relative_time;
pub use link_visibility::{
    LinkKey, LinkKind, LinkVisibility, NEAR_VIEWPORT_MARGIN_PX, VisibleLink,
    render_blocks_with_bounds,
};
pub use message_actions::reactions::{
    dismiss_all as dismiss_reaction_pickers, has_open_picker as has_open_reaction_picker,
    set_picker_open as set_reaction_picker_open,
};
pub use message_actions::set_hover_time_detail_formatter;
pub use messages::Messages;
pub use reply_header::{
    ReplyGate, ReplyTargetPreview, find_reply_target_index, render_reply_action_button,
    render_reply_header, reply_excerpt, reply_gate,
};
pub use row_facts::TimelineEntries;
pub use row_state::RowUiState;
pub use scrollbar::{OverlayScrollbar, ScrollbarState, render_overlay_scrollbar};
pub use selection::ext::LineAnchor;
pub use selection::{
    SelectionBlockId, SelectionPoint, TranscriptContextMenu, TranscriptSelection,
    with_message_scope, with_transcript_selection,
};
pub use selection_text::SelectionHost;
pub use timeline::{TimelineState, render_timeline_rail, with_message_tops};
pub use timeline_data::{
    MessageTops, ScrollbarGeometry, TimelineEntry, Tops, active_timeline_index,
    derive_timeline_entries, offset_from_thumb_y, offset_from_track_y, same_timeline_entries,
    scrollbar_geometry, should_show_timeline, timeline_bar_width, timeline_preview,
};
pub use view::{render_transcript_with_pill_windowed, render_transcript_with_scroll};
pub use wait_status::{WaitPhaseKind, WaitRowModel};

/// Internal layout-test hook exposing the fenced code-block scroll body so
/// headless tests in `wings-app` can attach a [`gpui::ScrollHandle`].
#[doc(hidden)]
pub fn code_body_for_layout_test(
    id: &str,
    lang: Option<&str>,
    code: &str,
    collapsed: bool,
    theme: &wings_ui::Theme,
) -> gpui::Stateful<gpui::Div> {
    markdown_render::build_code_body(id, lang, code, collapsed, theme)
}

/// Crate identifier.
pub const CRATE_NAME: &str = "wings-transcript";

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
    fn transcript_stub_wires_allowed_layers() {
        assert_eq!(wiring_summary(), (CRATE_NAME, "wings-protocol", "wings-ui"));
    }
}

#[cfg(test)]
mod layers_tests;
