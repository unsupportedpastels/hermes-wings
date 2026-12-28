//! Roving keyboard focus in visual strip order, independent of the front chat.

use super::{App, Strip, TabItem, Window};

impl Strip {
    pub(super) fn sync_focus(&mut self, tabs: &[TabItem], window: &mut Window, cx: &mut App) {
        let mut focused = None;
        let mut restore = None;
        self.focus.retain(|id, (old, handle)| {
            let at = tabs.iter().position(|t| t.id == *id);
            if handle.is_focused(window) {
                // Only a disappearing tab that still owns focus can hand it off. A menu
                // or composer that already took the keyboard must keep it.
                focused = at;
                if at.is_none() {
                    restore = Some((*old).min(tabs.len().saturating_sub(1)));
                }
            }
            at.is_some()
        });
        let entry = focused
            .or(restore)
            .or_else(|| tabs.iter().position(|t| t.active))
            .unwrap_or(0);
        for (at, tab) in tabs.iter().enumerate() {
            let handle = self
                .focus
                .remove(&tab.id)
                .map_or_else(|| cx.focus_handle(), |(_, h)| h);
            if restore == Some(at) {
                window.focus(&handle, cx);
            }
            self.focus.insert(
                tab.id.clone(),
                (at, handle.tab_index(0).tab_stop(at == entry)),
            );
        }
    }
}
