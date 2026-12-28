//! The canonical states a window can be put into for pictures and tests.

use super::*;

impl WingsWorkspace {
    /// Applies one of the 32 canonical state presets and updates the global [`Theme`].
    pub fn apply_preset(&mut self, state_id: &str, cx: &mut C<'_>) -> bool {
        let (ws, th, sh) = (&mut self.workspace, &mut self.theme, &mut self.shell);
        let ok = apply_state_preset(ws, th, sh, state_id);
        if ok {
            self.shell.show_tab_bar = self.shell.active_nav.is_native();
            let ws = &self.workspace;
            self.transcript_scroll = scroll_handle_for_preset(ws.scroll_to_bottom, ws.scroll_top);
            self.transcript_follow = workspace_scroll::TranscriptFollowState::default();
            self.transcript_pill.reset();
            self.timeline.reset(&self.workspace.transcript);
            self.browser_pane.close(cx);
            self.inline_preview.reset();
            self.group_chats.reset_for_offline(cx);
            self.image_lightbox.clear();
            clarify::clear(self, None, cx);
            find_glue::clear(self, None, cx);
            find_glue::clear_pinned(self);
            self.sync_composer_input(cx);
            self.theme.set_global(cx);
            sync_window_appearance(self.theme, cx);
            self.secondary.sync_theme(self.theme, cx);
            cx.notify();
        }
        ok
    }
}
