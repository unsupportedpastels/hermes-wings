//! Edit menu commands routed through GPUI actions. The focused text box handles them, so
//! the menu offers them only while one has the keyboard, and `Undo`/`Redo` also run from the
//! macOS `Edit` menu (where GPUI sends both through `handleGPUIMenuItem:`).

use gpui::{ClipboardItem, Context, Div, EntityInputHandler, InteractiveElement, Window};

use crate::input::ComposerInput;
use crate::input_keys::{delete_backward, paste_text};

gpui::actions!(wings_edit, [PasteAndMatchStyle, Delete]);
// Keep the `wings_app` namespace so keymap and menu action names stay `wings_app::*`.
gpui::actions!(wings_app, [Undo, Redo, Cut, Copy, Paste, SelectAll]);

impl ComposerInput {
    /// Attaches Edit-menu action listeners to a rendered [`ComposerInput`] container.
    pub(crate) fn attach_edit_actions(el: Div, cx: &mut Context<Self>) -> Div {
        el.on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::cut_action))
            .on_action(cx.listener(Self::copy_action))
            .on_action(cx.listener(Self::paste_action))
            .on_action(cx.listener(Self::select_all_action))
            .on_action(cx.listener(Self::paste_plain))
            .on_action(cx.listener(Self::delete))
    }

    fn cut_action(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_masked()
            && let Some(removed) = self.draft.cut()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(removed));
            self.finish_edit(true, window, cx);
        }
    }

    fn copy_action(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_masked() {
            self.copy_selection(cx);
        }
    }

    fn paste_action(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            self.paste(item, window, cx);
        }
    }

    fn select_all_action(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.draft.state.text.len();
        self.apply_selection(0, len, false, true, window, cx);
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.history(false) {
            self.finish_edit(true, window, cx);
        }
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.history(true) {
            self.finish_edit(true, window, cx);
        }
    }

    /// Pastes text only; an image on the clipboard stays there.
    pub(crate) fn paste_plain(
        &mut self,
        _: &PasteAndMatchStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            let changed = paste_text(&mut self.draft, &text, self.single_line);
            self.finish_edit(changed, window, cx);
        }
    }

    /// Deletes the selection, or the character before the caret, as Chromium's command does.
    pub(crate) fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        let chips = !self.single_line && !self.is_masked();
        if delete_backward(&mut self.draft, false, false, chips) {
            self.finish_edit(true, window, cx);
        }
    }

    /// Appends pasted `text` inline at the end of the draft as its own undoable
    /// edit and emits `Changed`. When `trim_trailing` is `true`, trailing
    /// whitespace on the existing draft is replaced by a single space when
    /// non-empty (matching Hermes Desktop `use-composer-draft.ts`); otherwise
    /// existing trailing whitespace is preserved without doubling (matching
    /// `room-composer-claim.ts`).
    pub fn paste_inline_at_end(
        &mut self,
        text: &str,
        trim_trailing: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if text.is_empty() {
            return false;
        }
        self.draft.finish_mark();
        let cur_len = self.draft.state.text.len();
        let (base_end, sep) = if trim_trailing {
            let trimmed = self.draft.state.text.trim_end().len();
            (trimmed, if trimmed > 0 { " " } else { "" })
        } else {
            let needs_space = cur_len > 0
                && !self
                    .draft
                    .state
                    .text
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            (cur_len, if needs_space { " " } else { "" })
        };
        let combined = if sep.is_empty() {
            text.to_owned()
        } else {
            format!("{sep}{text}")
        };
        let sanitized = crate::input_keys::sanitize_for_mode(&combined, self.single_line);
        let changed = self
            .draft
            .replace(base_end..cur_len, &sanitized, false, None, false);
        self.finish_edit(changed, window, cx);
        changed
    }
}
