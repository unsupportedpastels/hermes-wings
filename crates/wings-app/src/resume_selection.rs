//! A subscription can turn over while one window is still reading the same chat.
//! Keep the mounted selection itself, never a copy to put back after a reply.
use super::{Client, ConnectionMode, NavDestination, Phase, WingsWorkspace as Ws, project_window};
use crate::workspace::workspace_scroll::timeline_glue::navigation;
use std::hash::{DefaultHasher, Hash, Hasher};
use wings_transcript::model::TranscriptMessage;

/// Unlike a clickable target this identity deliberately excludes the new RPC
/// binding and subscription. Both change during an automatic reattach.
struct Owner {
    connection: String,
    generation: u64,
    slot: u64,
    url: String,
    profile: String,
    view: u64,
    stored: String,
    runtime: String,
    epoch: String,
    execution: u64,
}

#[derive(Default)]
pub(crate) struct CopyScope {
    owner: Option<Owner>,
    pub(crate) pending: bool,
    mode: Option<ConnectionMode>,
}

impl CopyScope {
    // Called inside the window's projection guard, before the global tab is
    // restored. Do not allocate a new set of strings on each streaming delta.
    fn observe(&mut self, client: &Client, connection: &str, generation: u64) -> bool {
        let Some(tab) = client.tabs.get(client.selected) else {
            *self = Self::default();
            return false;
        };
        let chat = &tab.chat;
        let phase = client.phase_for(tab);
        self.pending = phase != Phase::Online || chat.subscription.is_empty();
        let valid = match phase {
            Phase::Setup => false,
            Phase::Lost | Phase::Connecting => client.tab_recovery_retryable(tab),
            Phase::Online => !self.pending || client.opening_tab(tab.view_id),
        };
        let Some(url) = client.gateway_url_for(tab).filter(|url| {
            valid
                && !url.is_empty()
                && !tab.retry
                && !tab.history.is_historical()
                && !chat.stored.is_empty()
                && !chat.id.is_empty()
                && !chat.epoch.is_empty()
                && tab.profile == client.profile()
        }) else {
            self.owner = None;
            self.pending = false;
            return false;
        };
        let slot = client.agent_slot();
        if self.owner.as_ref().is_some_and(|o| {
            o.connection == connection
                && o.generation == generation
                && o.slot == slot
                && o.url == url
                && o.profile == tab.profile
                && o.view == tab.view_id
                && o.stored == chat.stored
                && o.runtime == chat.id
                && o.epoch == chat.epoch
                && o.execution == chat.generation
        }) {
            return true;
        }
        self.owner = Some(Owner {
            connection: connection.into(),
            generation,
            slot,
            url: url.into(),
            profile: tab.profile.clone(),
            view: tab.view_id,
            stored: chat.stored.clone(),
            runtime: chat.id.clone(),
            epoch: chat.epoch.clone(),
            execution: chat.generation,
        });
        false
    }
}

pub(crate) fn reading(ws: &Ws) -> bool {
    let reader = &ws.live.copy_scope;
    let selection = &ws.workspace.transcript.selection;
    ws.is_live_mode()
        && ws.shell.active_nav == NavDestination::Chats
        && !crate::workspace_mutations::group_chat_glue::has_active_room(ws)
        && !navigation::historical(ws)
        && !selection.is_dragging()
        && selection.has_selection()
        && reader.mode == Some(ws.connection_mode)
        && reader.owner.as_ref().is_some_and(|o| {
            ws.live
                .last_timeline_rev
                .is_some_and(|(view, _, _)| view == o.view)
                && ws.workspace.active_session_id.as_ref() == Some(&o.stored)
                && ws.workspace.active_profile == o.profile
                && ws.live.connection_generation == o.generation
                && ws.workspace.connection_id == o.connection
        })
}

// Ranges use message indices and UTF-8 offsets. Verify the entire previously
// displayed prefix, including offscreen endpoints, on a reconnect rebuild.
// An append is safe; rewriting or removing any of those rows is not. Neither
// this stamp nor any selected text is stored between projections.
fn prose(rows: &[TranscriptMessage]) -> u64 {
    let mut hash = DefaultHasher::new();
    for m in rows {
        (
            &m.id,
            m.role,
            &m.content,
            &m.reasoning_summary,
            m.error_card.is_some(),
        )
            .hash(&mut hash);
    }
    hash.finish()
}

pub(super) fn project(ws: &mut Ws, client: &mut Client) {
    let reader = &mut ws.live.copy_scope;
    let was_pending = reader.pending;
    let tracked = reader.owner.is_some();
    let same = reader.observe(
        client,
        &ws.workspace.connection_id,
        ws.live.connection_generation,
    );
    let changed_mode = reader.mode.replace(ws.connection_mode) != Some(ws.connection_mode);
    let boundary = changed_mode || was_pending != reader.pending;
    let tr = &ws.workspace.transcript;
    if boundary {
        tr.selection.dismiss_context_menu();
        tr.selection.clear_reply_highlight();
    }
    if tr.selection.has_selection() && ((tracked && !same) || (boundary && (!same || !reading(ws))))
    {
        tr.selection.clear();
    }
    let changing = was_pending
        && client.tabs.get(client.selected).is_some_and(|t| {
            ws.live
                .last_timeline_rev
                .is_none_or(|(_, rev, _)| rev != t.chat.timeline_revision)
        });
    let before = ((boundary || changing) && tr.selection.has_selection())
        .then(|| (tr.messages.len(), prose(&tr.messages)));
    project_window(client, &mut ws.live, &mut ws.workspace, &mut ws.shell);
    let tr = &ws.workspace.transcript;
    if let Some((len, stamp)) = before
        && tr
            .messages
            .get(..len)
            .is_none_or(|rows| prose(rows) != stamp)
    {
        tr.selection.clear();
    }
}
