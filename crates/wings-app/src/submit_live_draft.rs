//! Multi-window-bound live composer draft submission for [`WingsWorkspace`].

use gpui::{BorrowAppContext, Context};
use wings_composer::model::ComposerAction as Ca;
use wings_i18n::generated::strings as s;
use wings_shell::model::ToastTone as Tone;

use crate::globals::ProtocolClientGlobal as ClientGlobal;
use crate::live_client::helpers::{displayed_tab, focus_displayed_view_guard, restore_view_guard};
use crate::workspace::WingsWorkspace;
use crate::workspace::draft_store::displayed_view_id;

type C<'a> = Context<'a, WingsWorkspace>;

impl WingsWorkspace {
    pub(crate) fn can_submit_live(&self, cx: &Context<Self>) -> bool {
        if self.is_active_tab_online(cx) || self.is_active_tab_restarting(cx) {
            return true;
        }
        let displayed = displayed_view_id(self);
        self.is_live_mode()
            && cx.try_global::<ClientGlobal>().is_some_and(|g| {
                displayed_tab(&g.0, displayed).is_some_and(|tab| g.0.can_queue_while_opening(tab))
            })
    }
    /// Submits the composer draft in live mode against this window's displayed view
    /// without wiping it while offline or redirecting to another window's active tab.
    pub(crate) fn submit_live_draft(&mut self, cx: &mut C<'_>) {
        let _ = self.submit_live_draft_admitted(cx);
    }

    /// Like [`Self::submit_live_draft`], returning `true` only when the protocol client
    /// admitted the draft submission or queued-edit save.
    pub(crate) fn submit_live_draft_admitted(&mut self, cx: &mut C<'_>) -> bool {
        if !self.can_submit_live(cx) {
            let m = "Connect to a Hermes server to send messages";
            self.toast(m, None, Tone::Neutral, cx);
            return false;
        }
        let displayed = displayed_view_id(self);
        let g = &cx.global::<ClientGlobal>().0;
        let Some(target_tab) = displayed_tab(g, displayed) else {
            return false;
        };
        let loading = target_tab.files.reading() || target_tab.files.is_sending();
        let has_queue = target_tab.queue.editing.is_some() || target_tab.queue.has_visible();
        if loading {
            let m = Some("Wait for attachments to finish loading.".into());
            self.toast("Preparing attachments", m, Tone::Neutral, cx);
            return false;
        }
        let (raw, cp) = (
            self.workspace.composer.text.clone(),
            &mut self.workspace.composer,
        );
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() && cp.attachments.is_empty() && !has_queue {
            cp.text.clear();
            self.flush_live_draft(cx);
            let _ = crate::queue_glue::promote_failed_submission_if_empty(self, cx);
            self.sync_composer_input(cx);
            return false;
        }
        cp.apply_action(Ca::DismissMenu);
        let sent = trimmed.clone();
        if let Some((prev, v, next, rec, err, sync_reply, silent_keep, admitted)) = cx
            .update_global::<ClientGlobal, _>(|g, _| {
                let c = &mut g.0;
                let (i, prev) = focus_displayed_view_guard(c, displayed)?;
                let before = c.tabs.get(i)?.view_id;
                let editing = c.tabs.get(i)?.queue.editing.is_some();
                let was_held = c.tabs.get(i).is_some_and(|t| t.has_held_enter());
                c.tabs.get_mut(i)?.draft = trimmed;
                let admitted = if !editing && c.can_queue_while_opening(c) {
                    c.queue_current_draft()
                } else {
                    c.send_checked()
                };
                let tab = c.tabs.get_mut(c.selected)?;
                let still_editing = tab.queue.editing.is_some();
                let held = !editing && !admitted && tab.view_id == before && tab.has_held_enter();
                let keep = if editing {
                    tab.view_id == before && still_editing
                } else {
                    !admitted && tab.view_id == before && !sent.is_empty() && tab.draft == sent
                };
                let err = ((keep || tab.has_pending_confirmation()) && !tab.error.is_empty())
                    .then(|| tab.error.clone());
                let silent_keep = !editing && keep && !held && err.is_none();
                let next = if keep { raw } else { tab.draft.clone() };
                tab.draft.clone_from(&next);
                let rec = (!editing && (!keep || (held && !was_held)) && !sent.is_empty())
                    .then_some(sent);
                Some((
                    prev,
                    tab.view_id,
                    next,
                    rec,
                    err,
                    editing && !still_editing,
                    silent_keep,
                    admitted,
                ))
            })
        {
            crate::queue_glue::finish_live_submit(self, v, next, rec, err, sync_reply, cx);
            let handoffs = cx.global::<ClientGlobal>().0.handoffs.drain();
            self.start_handoffs(handoffs, cx);
            if silent_keep {
                self.toast(s::DESKTOP_SESSION_UNAVAILABLE, None, Tone::Warning, cx);
            }
            if prev.is_some() {
                cx.update_global::<ClientGlobal, _>(|g, _| restore_view_guard(&mut g.0, prev));
            }
            return admitted;
        }
        false
    }
}
