//! Chat changes are a lifetime boundary for GPUI's retained input handlers.
use gpui::{AppContext, Context, Entity};

use super::{ComposerInput, ComposerInputEvent};

impl ComposerInput {
    pub(super) fn emit_change(&self, cx: &mut Context<Self>) {
        self.change_pending.set(true);
        cx.emit(ComposerInputEvent::Changed(self.text().to_owned()));
    }

    /// Acknowledge a Changed event, or flush the latest committed value before
    /// switching chats if GPUI hasn't delivered that event yet.
    pub fn take_pending_change(&self) -> Option<&str> {
        self.change_pending
            .take()
            .then(|| self.draft.committed_text())
    }

    /// Keep the candidate and its range intact. Publish only the committed
    /// draft plus the incoming words, never the visible preedit.
    pub fn append_dictation_while_marked(&mut self, words: &str, cx: &mut Context<Self>) {
        self.draft.append_during_composition(words);
        self.reset_after_replacement(cx);
        self.change_pending.set(true);
        cx.emit(ComposerInputEvent::Changed(
            self.draft.committed_text().to_owned(),
        ));
    }

    /// Transfer keyboard focus and paste policy, never the outgoing draft,
    /// selection, undo stack or subscriptions. Old adapters retain only `self`.
    pub fn next_chat_input(&mut self, text: String, cx: &mut Context<Self>) -> Entity<Self> {
        self.focus_subs = None;
        cx.new(|cx| {
            let mut next = Self::new(self.placeholder.clone(), false, cx);
            std::mem::swap(&mut next.focus_handle, &mut self.focus_handle);
            next.on_paste_image = self.on_paste_image.take();
            next.on_paste_text = self.on_paste_text.take();
            next.set_text(text, cx);
            next
        })
    }
}
