//! The selected page belongs to this window, not to a protocol tab. Swap the
//! live projection back in for every model update (including token deltas) so
//! normal reuse, pending prompts, attachments and overview stay live.
use super::{Owner, WingsWorkspace as Ws};
use crate::live_client::LiveState;
use crate::live_project_rows::{project_rows_onto, tool_row_rules};
use std::collections::HashMap;
use wings_protocol::core::{
    Client, Tab,
    history::timeline::{Read, Window},
    reactions::{ReactionRow, ReactionScope},
};
use wings_transcript::{Messages, artifact::ArtifactIndex, model::TranscriptState};

#[derive(Default)]
struct Presentation {
    messages: Messages,
    artifacts: ArtifactIndex,
    wait: wings_transcript::WaitRowModel,
    busy: bool,
    provider_wait: Option<String>,
}

impl Presentation {
    fn swap(&mut self, tr: &mut TranscriptState) {
        use std::mem::swap;
        swap(&mut self.messages, &mut tr.messages);
        swap(&mut self.artifacts, &mut tr.artifacts);
        swap(&mut self.wait, &mut tr.wait);
        swap(&mut self.busy, &mut tr.busy);
        swap(&mut self.provider_wait, &mut tr.provider_wait);
    }
}

pub(crate) struct Display {
    pub(super) owner: Owner,
    pub(super) page: Window,
    pub(super) request: Read,
    pub(super) back: Vec<Read>,
    reactions: (ReactionScope, Vec<ReactionRow>),
    other: Presentation,
}

impl Display {
    pub(super) fn live(&self) -> &Messages {
        &self.other.messages
    }

    pub(crate) fn reactions(&self, view: u64) -> Option<&(ReactionScope, Vec<ReactionRow>)> {
        (self.owner.scope.view == view).then_some(&self.reactions)
    }

    pub(super) fn new(
        owner: Owner,
        mut page: Window,
        request: Read,
        back: Vec<Read>,
        client: &mut Client,
    ) -> Option<Self> {
        let reactions = page.bind_reactions(client, &owner.scope)?;
        Some(Self {
            reactions,
            owner,
            page,
            request,
            back,
            other: Presentation::default(),
        })
    }

    pub(super) fn show(mut self, ws: &mut Ws, client: &Client) {
        let tr = &mut ws.workspace.transcript;
        take(&mut ws.live, tr);
        let mut tab = Tab::default();
        tab.chat.rows = std::mem::take(&mut self.page.rows);
        let rows = tab.rows();
        let mut messages = Vec::with_capacity(rows.len());
        project_rows_onto(
            rows,
            0,
            crate::live_project::reuse::current_epoch_s(),
            &mut messages,
            &mut HashMap::new(),
        );
        crate::prompt_glue::mark(rows, &mut messages);
        crate::approval_glue::display::apply(client, rows, &mut messages);
        wings_transcript::chat_cards::fold_review_notes(&mut messages);
        crate::content_cards_glue::add_cards(&mut messages, false);
        super::super::older::open_unloaded_replies(&mut messages, true);
        tool_row_rules::sync_row_status(&tab, &mut messages);
        self.page.rows = tab.chat.rows;
        self.other.artifacts = wings_transcript::artifact::index(&messages);
        self.other.messages = messages.into();
        self.other.swap(tr);
        tr.refresh_facts();
        tr.message_tops.borrow_mut().clear();
        ws.live.project_cache.finished.display = Some(Box::new(self));
    }
}

pub(crate) fn take(live: &mut LiveState, tr: &mut TranscriptState) -> Option<Box<Display>> {
    let mut display = live.project_cache.finished.display.take()?;
    display.other.swap(tr);
    Some(display)
}

pub(crate) fn restore(
    page: Option<Box<Display>>,
    client: &Client,
    live: &mut LiveState,
    tr: &mut TranscriptState,
) {
    let Some(mut display) = page else { return };
    let owner = &display.owner;
    // A changed subscription, rewrite, or foreground decision retires the page.
    if client
        .tabs
        .get(client.selected)
        .is_none_or(|tab| tab.view_id != owner.scope.view || !tab.chat.questions.is_empty())
        || !owner.current(client, live.connection_generation)
        || !tr.has_older
        || tr.messages.is_empty()
    {
        tr.message_tops.borrow_mut().clear();
        return;
    }
    display.other.swap(tr);
    live.project_cache.finished.display = Some(display);
}
