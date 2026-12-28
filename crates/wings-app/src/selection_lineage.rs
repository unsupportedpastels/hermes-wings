//! Captures the active transcript's lineage so range selections survive older-page
//! prepends only within the exact same live chat incarnation.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::App;
use wings_protocol::core::{Client, Tab};
use wings_shell::model::NavDestination;
use wings_transcript::selection::SelectionLineage;

use super::super::timeline_glue::navigation;
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::workspace_mutations::group_chat_glue::has_active_room;

fn hash_owner(ws: &WingsWorkspace, client: &Client, tab: &Tab) -> (u64, u64) {
    let (mut a, mut b) = (DefaultHasher::new(), DefaultHasher::new());
    0x9e37_79b9_7f4a_7c15u64.hash(&mut a);
    0xbf58_476d_1ce4_e5b9u64.hash(&mut b);
    let url = client.gateway_url_for(tab).unwrap_or_default();
    let tuple = (
        ws.workspace.connection_id.as_str(),
        ws.live.connection_generation,
        url,
        tab.profile.as_str(),
        tab.view_id,
        tab.chat.stored.as_str(),
        tab.chat.id.as_str(),
        tab.chat.epoch.as_str(),
    );
    tuple.hash(&mut a);
    tuple.hash(&mut b);
    (a.finish(), b.finish())
}

fn capture(ws: &WingsWorkspace, cx: &App) -> SelectionLineage {
    if !ws.is_live_mode()
        || ws.shell.active_nav != NavDestination::Chats
        || ws.show_connect()
        || has_active_room(ws)
    {
        return SelectionLineage::Detached;
    }
    if navigation::historical(ws) {
        return SelectionLineage::Historical;
    }
    let Some(client) = cx.try_global::<Pcg>().map(|g| &g.0) else {
        return SelectionLineage::Unbound;
    };
    let Some((view, _, _)) = ws.live.last_timeline_rev else {
        return SelectionLineage::Unbound;
    };
    let Some(tab) = client.tabs.iter().find(|t| t.view_id == view) else {
        return SelectionLineage::Detached;
    };
    let active_match = ws.live.multi_window_pinned
        || client
            .tabs
            .get(client.selected)
            .is_some_and(|t| t.view_id == view);
    let tab_sid = [tab.chat.stored.as_str(), tab.chat.id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty());
    if !active_match
        || tab.profile != ws.workspace.active_profile
        || ws.workspace.active_session_id.as_deref() != tab_sid
    {
        return SelectionLineage::Detached;
    }
    if tab.history.is_historical() {
        return SelectionLineage::Historical;
    }
    if tab.chat.stored.is_empty() {
        return SelectionLineage::Unbound;
    }
    let owner = hash_owner(ws, client, tab);
    if ws.connection_mode == ConnectionMode::Connected
        && let Some(scope) = client.timeline_scope(view)
    {
        return SelectionLineage::Live { owner, scope };
    }
    SelectionLineage::Pending { owner }
}

/// Reconciles any active range selection against `ws.workspace.transcript.messages`.
pub(super) fn sync(ws: &WingsWorkspace, cx: &App) {
    let tr = &ws.workspace.transcript;
    if !tr.selection.has_tracked_range() {
        return;
    }
    tr.selection
        .reconcile_messages(&tr.messages, capture(ws, cx));
}
