//! Host timer wiring for failed `config.get {key: "busy"}` retries and
//! persisted-draft clearing when a held busy-turn Enter finally dispatches.

use gpui::{BorrowAppContext, Context, Window};

use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

/// Drains scheduled busy-mode retries and syncs any draft cleared by a released held Enter.
pub(crate) fn tick(ws: &mut WingsWorkspace, window: &mut Window, cx: &mut Context<WingsWorkspace>) {
    if !cx.has_global::<Pcg>() {
        return;
    }
    let displayed = displayed_view_id(ws);
    let (retries, cleared_draft) = cx.update_global::<Pcg, _>(|g, _| {
        let retries = g.0.take_busy_mode_retries();
        let mut cleared = None;
        if let Some(vid) = displayed
            && g.0.take_released_held_enter(vid)
            && let Some(tab) = g.0.tabs.iter().find(|t| t.view_id == vid)
        {
            cleared = Some((vid, tab.draft.clone()));
        }
        (retries, cleared)
    });
    for retry in retries {
        let delay = retry.delay;
        ws.schedule_client_tick(delay, window, cx, move |c| c.retry_busy_input_mode(&retry));
    }
    if let Some((vid, next)) = cleared_draft {
        ws.set_live_draft_snapshot(Some(vid), next, cx);
    }
}
