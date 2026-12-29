//! Forget a tab's socket attachment when the gateway archives its chat.
//!
//! Newer gateways park every subscriber of an archived chat so background
//! results save as notes instead of running billed turns (`5a34bff91b`,
//! `e3106c2152`). We clear the local `subscription` and mark `archived_parked`
//! without sending an immediate `session.resume` (which would unpark it), then
//! resume once when the user switches back to or reopens that tab.

use super::*;
use crate::core::events::frame_fences_ok;

impl Client {
    pub(in crate::core) fn note_archived_frame(&mut self, event: &Event, through: u64) {
        let Event::Notification { method, params } = event else {
            return;
        };
        if method != "event" || field(params, "type") != "session.updated" {
            return;
        }
        let payload = &params["payload"];
        if payload["archived"] != true || !self.in_scope(params) || !self.in_scope(payload) {
            return;
        }
        let top_sid = field(params, "session_id");
        let sid = if top_sid.is_empty() {
            field(payload, "session_id")
        } else {
            top_sid
        };
        if sid.is_empty() {
            return;
        }
        let slot = self.slot;
        for tab in self.tabs.iter_mut().filter(|t| {
            t.slot == slot
                && t.binding <= through
                && (t.owns_session(sid)
                    || t.chat.id == sid
                    || t.chat.stored == sid
                    || t.lookup == sid)
        }) {
            let on_stream = !tab.chat.id.is_empty() && top_sid == tab.chat.id;
            if on_stream && !frame_fences_ok(&tab.chat, params, payload) {
                continue;
            }
            tab.chat.subscription.clear();
            tab.archived_parked = true;
        }
    }

    pub(super) fn resume_if_parked(&mut self, index: usize) {
        if self.phase != Phase::Online {
            return;
        }
        let Some(view_id) = self
            .tabs
            .get(index)
            .filter(|t| t.archived_parked)
            .map(|t| t.view_id)
        else {
            return;
        };
        if !self.opening_tab(view_id) {
            self.with_tab(index, Self::refresh_chat);
        }
    }

    // A confirmed deletion removes replay references, not unsent work. Preserve
    // attachments and text as detached drafts; never resume their retired IDs.
    pub fn retire_closed(&mut self, profile: &str, ids: &[String]) {
        if profile != self.profile() {
            return;
        }
        for id in ids {
            self.reader.cache.remove_for_session(profile, id);
            self.forget_saved_chat(profile, id);
        }
        self.note_removed_sessions(ids);
        self.forget_unsent_of(profile, ids);
        for tab in &mut self.tabs {
            if tab.slot == self.slot && ids.iter().any(|id| tab.owns_session(id)) {
                if tab.return_opening_input() {
                    tab.error = "This chat was deleted. Your message was not sent.".into();
                }
                tab.retired_replay = true;
            }
        }
        self.closed.retain_mut(|entry| {
            if entry.slot != self.slot
                || !ids.contains(&entry.stored) && !ids.contains(&entry.lookup)
            {
                return true;
            }
            entry.stored.clear();
            entry.lookup.clear();
            !entry.draft.is_empty() || entry.files.any() || !entry.unsent.is_empty()
        });
    }
}
