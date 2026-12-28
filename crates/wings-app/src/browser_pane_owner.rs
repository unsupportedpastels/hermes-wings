//! Ownership tracking for the right-hand in-app browser pane.
//!
//! A pinned page stays visible when switching chats inside the same profile and
//! connection, but it keeps belonging to the chat that opened it. Another chat
//! must not act on, read, overwrite, or close it, and unpinning it while another
//! chat is in front closes it instead of transferring ownership.

use super::Ws;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::live_client::helpers::displayed_tab;
use crate::workspace::{ConnectionMode, draft_store::displayed_view_id};
use crate::workspace_mutations::norm_profile;
use gpui::App;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace_actions) struct BrowserPaneScope {
    conn_gen: u64,
    mode: ConnectionMode,
    profile: String,
    session_id: Option<String>,
    stored_id: Option<String>,
    tab_id: Option<String>,
}

impl BrowserPaneScope {
    pub(super) fn capture(ws: &Ws, cx: &App) -> Self {
        let live_ids = ws
            .is_live_mode()
            .then(|| cx.try_global::<Pcg>())
            .flatten()
            .and_then(|g| displayed_tab(&g.0, displayed_view_id(ws)))
            .map(|tab| {
                let id = (!tab.chat.id.is_empty()).then(|| tab.chat.id.clone());
                let stored = (!tab.chat.stored.is_empty()).then(|| tab.chat.stored.clone());
                (id, stored, tab.profile.clone())
            });
        let (live_id, live_stored, live_profile) = live_ids.unwrap_or((None, None, String::new()));
        let profile = if !ws.workspace.active_profile.trim().is_empty() {
            ws.workspace.active_profile.clone()
        } else {
            live_profile
        };
        let active = ws.workspace.active_session_id.clone();
        let matches_live = active.is_none() || active == live_id || active == live_stored;
        let session_id = active.or_else(|| matches_live.then_some(live_id).flatten());
        let stored_id = matches_live
            .then_some(live_stored)
            .flatten()
            .filter(|s| Some(s) != session_id.as_ref());
        Self {
            conn_gen: ws.live.connection_generation,
            mode: ws.connection_mode,
            profile,
            session_id,
            stored_id,
            tab_id: ws.shell.active_tab().map(|t| t.id.clone()),
        }
    }

    pub(super) fn crosses_boundary(&self, other: &Self) -> bool {
        self.conn_gen != other.conn_gen
            || self.mode != other.mode
            || norm_profile(&self.profile) != norm_profile(&other.profile)
    }

    /// True when `other` is the same chat (or an unsaved chat on the same tab
    /// receiving its first session id).
    pub(super) fn same_chat(&self, other: &Self) -> bool {
        if self.crosses_boundary(other) {
            return false;
        }
        let ids_match = |a: &Option<String>, b: &Option<String>| {
            a.as_deref().is_some_and(|x| b.as_deref() == Some(x))
        };
        if ids_match(&self.session_id, &other.session_id)
            || ids_match(&self.stored_id, &other.stored_id)
            || ids_match(&self.session_id, &other.stored_id)
            || ids_match(&self.stored_id, &other.session_id)
        {
            return true;
        }
        self.tab_id.is_some()
            && self.tab_id == other.tab_id
            && self.session_id.is_none()
            && self.stored_id.is_none()
            && (other.session_id.is_some() || other.stored_id.is_some())
    }

    /// True when `session` in `profile` owns this pane.
    pub(in crate::workspace_actions) fn owned_by(
        &self,
        session: Option<&str>,
        profile: &str,
    ) -> bool {
        let Some(session) = session.filter(|s| !s.is_empty()) else {
            return false;
        };
        if norm_profile(&self.profile) != norm_profile(profile) {
            return false;
        }
        self.session_id.as_deref() == Some(session) || self.stored_id.as_deref() == Some(session)
    }
}
