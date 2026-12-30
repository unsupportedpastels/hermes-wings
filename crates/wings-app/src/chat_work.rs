//! Park just unfinished input. Never keep a chat view alive behind a tab,
//! and never revive its mouse handlers, async completions or IME adapter.
use super::*;
use crate::prompt_glue::transfer::Pending;

#[derive(Default)]
pub(crate) struct Cache {
    retiring: Option<Host>,
    hidden: HashMap<u64, Work>,
}
struct Work {
    owner: Owner,
    edit: Option<Pending>,
    find_open: bool,
    query: String,
    answers: HashMap<(String, String), String>,
    deny: Option<(String, String)>,
    reading: Option<workspace_scroll::Bookmark>,
}

impl Work {
    fn take(ws: &mut Ws, owner: Owner, cx: &mut Context<Ws>) -> Option<Self> {
        ws.flush_pending_input(cx);
        // The queue editor uses the protocol tab's draft and prior_draft.
        // Only the remaining fields live exclusively in the editor.
        let edit = Pending::take(ws, owner.view, cx);
        let reading = workspace_scroll::Bookmark::capture(ws);
        let deny = ws
            .workspace
            .transcript
            .approval_ui
            .denying
            .clone()
            .and_then(|card| {
                ws.approval
                    .input
                    .as_ref()
                    .map(|(i, _)| (card, i.read(cx).text().to_owned()))
            });
        let transcript = &mut ws.workspace.transcript;
        let find_open = transcript.find.open;
        let query = transcript.find.query.clone();
        let answers = std::mem::take(&mut transcript.clarify_drafts);
        if edit.is_none()
            && !find_open
            && query.is_empty()
            && answers.is_empty()
            && deny.is_none()
            && reading.is_none()
        {
            return None;
        }
        Some(Self {
            owner,
            edit,
            find_open,
            query,
            answers,
            deny,
            reading,
        })
    }

    fn restore(self, ws: &mut Ws, cx: &mut Context<Ws>) {
        if self.owner.fit(ws.live.connection_generation, cx) != Fit::Same
            || super::super::draft_store::displayed_view_id(ws) != Some(self.owner.view)
        {
            return;
        }
        if let Some(edit) = self.edit {
            edit.restore(ws, self.owner.view, cx);
        }
        if self.find_open || !self.query.is_empty() {
            ws.workspace.transcript.find.open();
            if !self.query.is_empty() {
                ws.find
                    .input
                    .update(cx, |i, cx| i.set_text(self.query.clone(), cx));
                find_glue::apply_query(ws, self.query, false, cx);
            }
        }
        for ((card, q), text) in self.answers {
            // The question itself can come back later than its chat.
            let kept = &mut ws.workspace.transcript.clarify_drafts;
            kept.insert((card.clone(), q.clone()), text.clone());
            crate::clarify_input_glue::apply_draft_change(ws, &card, &q, &text);
        }
        if let Some((card, text)) = self.deny {
            crate::approval_glue::handle_ui(
                ws,
                wings_transcript::approval_state::ApprovalUiAction::BeginDeny(card),
                None,
                cx,
            );
            ws.approval.focus_input = false;
            if ws.workspace.transcript.approval_ui.denying.is_some()
                && let Some((input, _)) = &ws.approval.input
            {
                input.update(cx, |i, cx| i.set_text(text, cx));
            }
        }
        if let Some(mark) = self.reading {
            mark.apply(ws);
        }
        cx.notify();
    }
}

/// `false` when the view shows another chat now: its text goes with it.
pub(super) fn park(root: &mut Ws, slot: &Slot, cx: &mut Context<Ws>) -> bool {
    let owner = &slot.owner;
    if owner.fit(root.live.connection_generation, cx) == Fit::Other {
        return false;
    }
    if let Some(work) = slot
        .chat
        .update(cx, |ws, cx| Work::take(ws, owner.clone(), cx))
    {
        root.live
            .pane_inputs
            .get_or_insert_with(Default::default)
            .hidden
            .insert(owner.view, work);
    }
    true
}

pub(super) fn restore(root: &mut Ws, slot: &Slot, cx: &mut Context<Ws>) {
    if let Some(work) = root
        .live
        .pane_inputs
        .as_mut()
        .and_then(|s| s.hidden.remove(&slot.owner.view))
    {
        slot.chat.update(cx, |chat, cx| work.restore(chat, cx));
    }
}

// Tab reconciliation runs inside a client borrow. Save the inputs after the
// borrow ends, before the first ordinary (non-split) editor is drawn.
pub(crate) fn collapse(live: &mut crate::live_client::LiveState) {
    if let Some(host) = live.splits.take().and_then(|mut l| l.host.take()) {
        for slot in host.slots.values() {
            slot.owner.retired.set(true);
        }
        live.pane_inputs
            .get_or_insert_with(Default::default)
            .retiring = Some(host);
    }
}

pub(super) fn sync(root: &mut Ws, cx: &mut Context<Ws>) {
    let Some(mut cache) = root.live.pane_inputs.take() else {
        return;
    };
    if let Some(host) = cache.retiring.take() {
        let retired: Vec<u64> = host.slots.keys().copied().collect();
        for slot in host.slots.values() {
            let owner = &slot.owner;
            if owner.fit(root.live.connection_generation, cx) != Fit::Other
                && let Some(work) = slot
                    .chat
                    .update(cx, |chat, cx| Work::take(chat, owner.clone(), cx))
            {
                cache.hidden.insert(owner.view, work);
            }
        }
        drop(host);
        for view in retired {
            dismiss_jump_toast(root, view, cx);
            if cx.has_global::<Pcg>() {
                cx.global_mut::<Pcg>().0.pane_closed(view);
            }
        }
    }
    cache
        .hidden
        .retain(|_, w| w.owner.fit(root.live.connection_generation, cx) != Fit::Other);
    if !cache.hidden.is_empty() {
        root.live.pane_inputs = Some(cache);
    }
}
// Do this on the actual flat frame, not halfway through tab selection when
// the draft and the projected transcript can still name different chats.
pub(crate) fn before_frame(root: &mut Ws, cx: &mut Context<Ws>) {
    if root.live.pane_inputs.is_none()
        || root.live.splits.is_some()
        || !root.shell.active_nav.is_native()
    {
        return;
    }
    sync(root, cx);
    if let Some(view) = super::super::draft_store::displayed_view_id(root)
        && root
            .live
            .last_timeline_rev
            .is_some_and(|(v, _, _)| v == view)
        && let Some(work) = root.live.pane_inputs.as_mut().and_then(|cache| {
            let owner = &cache.hidden.get(&view)?.owner;
            (owner.fit(root.live.connection_generation, cx) == Fit::Same)
                .then(|| cache.hidden.remove(&view))?
        })
    {
        work.restore(root, cx);
    }
}

/// On window close keep the same protocol tabs, as for a running turn.
/// Transfer plain editor state to the remaining main window. It can take
/// delivery only after it has projected that exact view, never by chat ID.
pub(crate) fn hand_over(ws: &Entity<Ws>, next: gpui::EntityId, cx: &mut App) -> Vec<u64> {
    let mut work = ws.update(cx, |root, cx| {
        collapse(&mut root.live);
        sync(root, cx);
        root.sync_live_draft(cx);
        root.live
            .pane_inputs
            .take()
            .map(|c| c.hidden)
            .unwrap_or_default()
    });
    let mut keep: Vec<_> = work.keys().copied().collect();
    if !work.is_empty() {
        for win in crate::window_tabs::handles(cx) {
            if win
                .update(cx, |target, _, cx| {
                    if cx.entity_id() != next {
                        return false;
                    }
                    let cache = target.live.pane_inputs.get_or_insert_with(Default::default);
                    cache.hidden.extend(work.drain());
                    cx.notify();
                    true
                })
                .unwrap_or_default()
            {
                break;
            }
        }
    }
    let client = &cx.global::<Pcg>().0;
    keep.extend(
        client
            .tabs
            .iter()
            .filter(|t| t.queue.editing.is_some())
            .map(|t| t.view_id),
    );
    keep
}
