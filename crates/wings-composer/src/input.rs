//! Reusable GPUI `EntityInputHandler` text input backed by [`crate::draft::Draft`].
//!
//! Supports single-line and multiline wrapped editing, UTF-16 <-> UTF-8 IME conversion,
//! marked text composition, grapheme/word/line navigation, click/double/triple-click and
//! drag selection, clipboard copy/cut/paste, and undo/redo.

use std::ops::Range;
use wings_ui::scale::px;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Div, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, UTF16Selection, Window, div,
};
#[cfg(test)]
use wings_protocol::core::attachments::MAX_IMAGE;
use wings_ui::Theme;

use crate::caret_blink::{CaretBlinkState, CaretPhase};
use crate::draft::Draft;
use crate::history_ghost::{HistoryGhostState, try_accept_history_ghost};
use crate::input_element::{ComposerInputElement, TextLayout, should_blink_caret};
pub use crate::input_keys::ComposerInputEvent;
pub(crate) use crate::input_keys::{
    KeyCommand, PasteOutcome, command_allowed_when_masked, draft_text_for_range, insert_text,
    is_completion_owned_command, is_marked_vertical_key, move_vertical_logical, paste_clipboard,
    paste_text, replace_and_mark_draft, resolve_key_command, sanitize_for_mode,
};
#[cfg(test)]
use crate::input_keys::{delete_backward, delete_forward, resolve_key_command_for};
use crate::input_link_pill::LinkPill;
use crate::model::prompt_history::PromptHistory;

#[path = "input_handoff.rs"]
mod handoff;

type PasteImageHandler = Box<dyn Fn(&'static str, Vec<u8>, &mut App)>;

/// Interactive text input implementing [`Focusable`], [`EntityInputHandler`], and [`Render`].
pub struct ComposerInput {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) draft: Draft,
    pub(crate) placeholder: SharedString,
    pub(crate) hints: crate::hint_cycle::HintCycle,
    pub(crate) prompt_suggestion: bool,
    pub(crate) painted_prompt_suggestion: bool,
    pub(crate) history_ghost: HistoryGhostState,
    pub(crate) prompt_history: PromptHistory,
    pub(crate) completion_open: bool,
    pub(crate) single_line: bool,
    pub(crate) masked: bool,
    pub(crate) primary_selection: bool,
    pub(crate) upstream: bool,
    is_selecting: bool,
    pub(crate) goal_x: Option<Pixels>,
    pub(crate) scroll_x: Pixels,
    pub(crate) last_layout: Option<TextLayout>,
    pub(crate) last_bounds: Option<Bounds<Pixels>>,
    focus_subs: Option<[Subscription; 2]>,
    change_pending: std::cell::Cell<bool>,
    pub(crate) blink_epoch: usize,
    pub(crate) caret_blink: CaretBlinkState,
    pub(crate) last_scroll_epoch: usize,
    on_paste_image: Option<PasteImageHandler>,
    pub(crate) on_paste_text: Option<crate::input_keys::PasteTextHandler>,
    pub(crate) spellcheck: Option<crate::context_menu::SpellcheckHandler>,
    pub(crate) link_pill: LinkPill,
}
impl EventEmitter<ComposerInputEvent> for ComposerInput {}

impl Focusable for ComposerInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl ComposerInput {
    /// Creates an empty [`ComposerInput`] with the given `placeholder` and line mode.
    pub fn new(
        placeholder: impl Into<SharedString>,
        single_line: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: wings_ui::text_focus::mark(cx.focus_handle().tab_stop(true), cx),
            draft: Draft::default(),
            placeholder: placeholder.into(),
            hints: Default::default(),
            prompt_suggestion: false,
            painted_prompt_suggestion: false,
            history_ghost: HistoryGhostState::default(),
            prompt_history: PromptHistory::default(),
            completion_open: false,
            single_line,
            masked: false,
            primary_selection: false,
            upstream: false,
            is_selecting: false,
            goal_x: None,
            scroll_x: px(0.0),
            last_layout: None,
            last_bounds: None,
            focus_subs: None,
            change_pending: Default::default(),
            blink_epoch: 0,
            caret_blink: CaretBlinkState::default(),
            last_scroll_epoch: 0,
            on_paste_image: None,
            on_paste_text: None,
            spellcheck: None,
            link_pill: LinkPill::default(),
        }
    }
    pub(crate) fn reset_caret_blink(&mut self) {
        self.blink_epoch = self.blink_epoch.wrapping_add(1);
        self.caret_blink.reset();
        self.link_pill.dismiss_tip();
    }

    /// Returns the current blink lifecycle phase of the caret.
    pub fn caret_phase(&self) -> CaretPhase {
        self.caret_blink.phase
    }
    /// Returns the current UTF-8 buffer contents.
    pub fn text(&self) -> &str {
        &self.draft.state.text
    }

    /// Replaces the buffer contents programmatically and resets undo history without
    /// emitting [`ComposerInputEvent::Changed`].
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let sanitized = sanitize_for_mode(&text.into(), self.single_line);
        if self.draft.state.text == sanitized && self.draft.mark.is_none() {
            return;
        }
        self.change_pending.set(false);
        self.draft = Draft::new(sanitized);
        self.reset_after_replacement(cx);
    }

    pub(crate) fn reset_after_replacement(&mut self, cx: &mut Context<Self>) {
        self.history_ghost.clear_painted();
        self.prompt_history.reset_cursor();
        self.upstream = false;
        self.is_selecting = false;
        self.goal_x = None;
        self.scroll_x = px(0.0);
        self.last_layout = None;
        self.link_pill.clear();
        self.reset_caret_blink();
        cx.notify();
    }

    /// Drops the previous owner's history and unfinished composition, keeping committed text.
    pub fn reset_undo_history(&mut self) {
        if self.draft.mark.is_some() {
            self.last_layout = None;
            self.reset_caret_blink();
        }
        self.draft.reset_undo_history();
    }

    /// Clears the buffer contents and resets undo history, even when already empty.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.draft.state.text.is_empty() && self.draft.mark.is_none() {
            self.draft = Draft::default();
            self.history_ghost.clear_painted();
            self.prompt_history.reset_cursor();
            return;
        }
        self.set_text(String::new(), cx);
    }

    /// Updates the placeholder text displayed when the buffer is empty.
    pub fn set_placeholder(
        &mut self,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let next = placeholder.into();
        if self.placeholder != next {
            self.placeholder = next;
            cx.notify();
        }
    }

    /// Returns `true` when the buffer has no characters.
    pub fn is_empty(&self) -> bool {
        self.draft.state.text.is_empty()
    }

    /// Returns `true` when the input operates in single-line mode.
    pub fn is_single_line(&self) -> bool {
        self.single_line
    }

    /// Enables or disables bullet masking for secret/token inputs.
    pub fn set_masked(&mut self, masked: bool) {
        if self.masked != masked {
            self.masked = masked;
            if masked {
                self.history_ghost.set_enabled(false);
                self.link_pill.clear();
            }
            self.last_layout = None;
        }
    }

    /// Returns `true` when the input contents are rendered masked.
    pub fn is_masked(&self) -> bool {
        self.masked
    }

    /// Registers a handler invoked when a raster image is pasted into an unmasked multiline input.
    pub fn set_on_paste_image(&mut self, f: impl Fn(&'static str, Vec<u8>, &mut App) + 'static) {
        self.on_paste_image = Some(Box::new(f));
    }

    /// Selects the entire buffer (for example when pre-selecting an existing title on open).
    pub fn select_all(&mut self) {
        self.draft.finish_mark();
        self.draft.select_all();
        self.upstream = false;
        self.goal_x = None;
        self.reset_caret_blink();
    }

    /// Returns the ordered UTF-8 byte range of the current selection.
    pub fn selected_range(&self) -> Range<usize> {
        self.draft.selection()
    }

    /// Returns `true` when the active caret head precedes the selection anchor.
    pub fn selection_reversed(&self) -> bool {
        self.draft.state.head < self.draft.state.anchor
    }

    /// Returns the active IME composition range in UTF-8 bytes, if any.
    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.draft.mark.clone()
    }

    /// Returns the current caret offset in UTF-8 bytes.
    pub fn cursor_offset(&self) -> usize {
        self.draft.state.head
    }

    /// Collapses the selection to UTF-8 byte `caret` (clamped) without emitting `Changed`.
    pub fn set_cursor_offset(&mut self, caret: usize, cx: &mut Context<Self>) {
        let pos = self.draft.state.text.floor_char_boundary(caret);
        let st = &self.draft.state;
        if self.draft.mark.is_some() || st.anchor != pos || st.head != pos {
            self.draft.finish_mark();
            self.draft.select(pos, pos);
            (self.upstream, self.is_selecting, self.goal_x) = (false, false, None);
            self.reset_caret_blink();
            cx.notify();
        }
    }

    pub(crate) fn focus_handle_clone(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn ensure_focus_subs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_subs.is_some() {
            return;
        }
        let handle = self.focus_handle.clone();
        let on_focus = cx.on_focus(&handle, window, |this, _window, cx| {
            this.reset_caret_blink();
            cx.emit(ComposerInputEvent::FocusChanged(true));
            cx.notify();
        });
        let on_blur = cx.on_blur(&handle, window, |this, window, cx| {
            this.is_selecting = false;
            this.link_pill.dismiss_tip();
            this.history_ghost.clear_painted();
            if this.draft.mark.is_some() {
                this.unmark_text(window, cx);
            }
            cx.emit(ComposerInputEvent::FocusChanged(false));
            cx.notify();
        });
        self.focus_subs = Some([on_focus, on_blur]);
    }

    fn finish_composition(&mut self, cx: &mut Context<Self>) {
        if self.draft.finish_mark() && !self.single_line {
            self.emit_change(cx);
        }
    }

    pub(crate) fn apply_selection(
        &mut self,
        anchor: usize,
        head: usize,
        upstream: bool,
        clear_goal_x: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (anchor, head) = self.around_titles(anchor, head);
        // A caret move within the candidate does not accept it.
        if let Some(mark) = &self.draft.mark
            && (anchor.min(head) < mark.start || anchor.max(head) > mark.end)
        {
            self.finish_composition(cx);
        }
        self.draft.select(anchor, head);
        self.upstream = upstream;
        if clear_goal_x {
            self.goal_x = None;
        }
        self.reset_caret_blink();
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn move_cursor(
        &mut self,
        target: usize,
        extend: bool,
        upstream: bool,
        clear_goal_x: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (a, t) = (self.draft.state.anchor, target);
        let anchor = if extend { a } else { t };
        self.apply_selection(anchor, target, upstream, clear_goal_x, window, cx);
    }

    pub(crate) fn cached_layout(&self) -> Option<&TextLayout> {
        self.last_layout
            .as_ref()
            .filter(|l| l.text.as_ref() == self.text() && l.masked == self.masked)
    }

    fn move_vertical(
        &mut self,
        delta: isize,
        extend: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(layout) = self.cached_layout().cloned() {
            let head = self.draft.state.head;
            let row = layout.caret_row(head, self.upstream);
            let goal_x = self
                .goal_x
                .unwrap_or_else(|| layout.x_for_offset(row, head));
            self.goal_x = Some(goal_x);
            let next_row = if delta < 0 {
                row.checked_sub(1)
            } else {
                (row + 1 < layout.rows.len()).then_some(row + 1)
            };
            match next_row {
                None => {
                    let target = if delta < 0 { 0 } else { self.text().len() };
                    self.move_key(target, extend, false, false, window, cx);
                }
                Some(next_row) => {
                    let offset = layout.offset_for_x(next_row, goal_x);
                    let up = offset == layout.row_source_range(next_row).end;
                    self.move_key(offset, extend, up, false, window, cx);
                }
            }
            return;
        }
        let target = move_vertical_logical(self.text(), self.draft.state.head, delta);
        self.move_key(target, extend, false, false, window, cx);
    }

    fn row_edges(&self, offset: usize) -> Range<usize> {
        if let Some(layout) = self.cached_layout() {
            let row = layout.caret_row(offset, self.upstream);
            return layout.row_source_range(row);
        }
        line_bounds(self.text(), offset)
    }

    pub(crate) fn finish_edit(&mut self, changed: bool, window: &Window, cx: &mut Context<Self>) {
        self.finish_edit_inner(changed, true, window, cx);
    }

    pub(crate) fn finish_edit_inner(
        &mut self,
        changed: bool,
        reset_history: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.upstream = false;
        self.goal_x = None;
        self.last_layout = None;
        self.reset_caret_blink();
        if changed {
            if reset_history {
                self.prompt_history.reset_cursor();
            }
            self.history_ghost.clear_painted();
            self.painted_prompt_suggestion &= self.draft.state.text.is_empty();
            window.notify_text_input_changed(&self.focus_handle);
            // Filters search live. Message drafts publish only committed text.
            if self.single_line || self.draft.mark.is_none() {
                self.emit_change(cx);
            }
        } else {
            self.clear_stale_ghost_on_move();
            window.notify_text_selection_changed(&self.focus_handle);
        }
        cx.notify();
    }

    pub(crate) fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(selected) = self.draft.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_hint(cx);
        use KeyCommand as K;
        let Some(cmd) = resolve_key_command(&event.keystroke, self.single_line) else {
            return;
        };
        if !command_allowed_when_masked(cmd, self.masked) {
            cx.stop_propagation();
            return;
        }
        let composing = self.draft.mark.is_some();
        let m = event.keystroke.modifiers;
        let plain = !m.platform && !m.control && !m.alt && !m.shift && !m.function;
        if !composing && self.completion_open && plain && is_completion_owned_command(cmd) {
            return;
        }
        if composing
            && (matches!(cmd, K::Submit | K::Newline | K::Escape | K::Tab)
                || is_marked_vertical_key(cmd, plain && (self.single_line || self.completion_open)))
        {
            // Search fields already published the candidate; Escape releases it
            // without closing the popup. A forwarded Enter never confirms a draft.
            if self.single_line && cmd == K::Escape {
                self.unmark_text(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if !composing && try_accept_history_ghost(self, &event.keystroke, window, cx) {
            return;
        }
        let can_suggest = self.can_accept_prompt_suggestion() && plain;
        let len = self.draft.state.text.len();
        let head = self.draft.state.head;
        match cmd {
            K::SelectAll => self.apply_selection(0, len, false, true, window, cx),
            K::Copy => self.copy_selection(cx),
            K::Cut => {
                if let Some(removed) = self.draft.cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(removed));
                    self.finish_edit(true, window, cx);
                }
            }
            K::Paste if let Some(item) = cx.read_from_clipboard() => self.paste(item, window, cx),
            K::Paste => {}
            K::History { redo } if self.draft.history(redo) => self.finish_edit(true, window, cx),
            K::History { .. } => {}
            K::TransposeChars => self.run_mac_transpose(window, cx),
            K::Yank => self.run_mac_yank(window, cx),
            K::Submit if (m.platform || m.control) && !m.alt && !m.shift && !self.single_line => {
                cx.emit(ComposerInputEvent::Queue(self.draft.state.text.clone()));
            }
            K::Submit => cx.emit(ComposerInputEvent::Submit(self.draft.state.text.clone())),
            K::Newline => {
                let t = self.draft.target(None);
                let ch = self.draft.replace(t, "\n", false, None, true);
                self.finish_edit(ch, window, cx);
            }
            K::Tab if can_suggest => {
                window.prevent_default();
                cx.emit(ComposerInputEvent::AcceptSuggestion);
            }
            K::Tab => return,
            K::Escape if self.link_pill.dismiss_shown() => cx.notify(),
            K::Escape if can_suggest => cx.emit(ComposerInputEvent::DismissSuggestion),
            K::Escape => cx.emit(ComposerInputEvent::Escape),
            K::DeleteBackward { word, line } => {
                self.run_delete_key(&event.keystroke, false, word, line, window, cx);
            }
            K::DeleteForward { .. } if self.delete_title_ahead() => {
                self.finish_edit(true, window, cx);
            }
            K::DeleteForward { word, line } => {
                self.run_delete_key(&event.keystroke, true, word, line, window, cx);
            }
            K::MoveLeft { shift, word, line } => {
                let sel = self.draft.selection();
                let (t, ext) = if !sel.is_empty() && !shift && !word && !line {
                    (sel.start, false)
                } else if line {
                    (self.row_edges(head).start, shift)
                } else {
                    (self.draft.previous(word), shift)
                };
                self.move_key(t, ext, false, true, window, cx);
            }
            K::MoveRight {
                shift: false,
                word: false,
                line: false,
            } if can_suggest => cx.emit(ComposerInputEvent::AcceptSuggestion),
            K::MoveRight { shift, word, line } => {
                let sel = self.draft.selection();
                let (t, ext, up) = if !sel.is_empty() && !shift && !word && !line {
                    (sel.end, false, false)
                } else if line {
                    (self.row_edges(head).end, shift, true)
                } else {
                    (self.draft.next(word), shift, false)
                };
                self.move_key(t, ext, up, true, window, cx);
            }
            K::MoveUp { shift, doc } if doc || self.single_line => {
                self.move_key(0, shift, false, true, window, cx);
            }
            K::MoveUp {
                shift: false,
                doc: false,
            } if !composing && plain && self.try_recall_history(-1, window, cx) => {}
            K::MoveUp { shift, .. } => self.move_vertical(-1, shift, window, cx),
            K::MoveDown { shift, doc } if doc || self.single_line => {
                self.move_key(len, shift, false, true, window, cx);
            }
            K::MoveDown {
                shift: false,
                doc: false,
            } if !composing && plain && self.try_recall_history(1, window, cx) => {}
            K::MoveDown { shift, .. } => self.move_vertical(1, shift, window, cx),
            K::MoveHome { shift, doc } => {
                let t = if doc { 0 } else { self.row_edges(head).start };
                self.move_key(t, shift, false, true, window, cx);
            }
            K::MoveEnd { shift, doc } => {
                let t = if doc { len } else { self.row_edges(head).end };
                self.move_key(t, shift, true, true, window, cx);
            }
        }
        cx.stop_propagation();
    }

    pub(crate) fn hit_test_position(&self, position: Point<Pixels>) -> (usize, bool) {
        let (Some(bounds), Some(layout)) = (self.last_bounds, self.cached_layout()) else {
            return (self.draft.state.text.len(), false);
        };
        layout.hit_test(bounds, self.scroll_x, position)
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        self.settle_on_press(cx);
        w.focus(&self.focus_handle, cx);
        w.request_virtual_keyboard();
        cx.stop_propagation();
        let (off, up) = self.hit_test_position(ev.position);
        if ev.click_count == 2 {
            self.is_selecting = false;
            let r = self.draft.word(off);
            self.apply_selection(r.start, r.end, false, true, w, cx);
        } else if ev.click_count >= 3 {
            self.is_selecting = false;
            let r = if self.single_line {
                0..self.draft.state.text.len()
            } else {
                line_bounds(self.text(), off)
            };
            self.apply_selection(r.start, r.end, false, true, w, cx);
        } else {
            self.is_selecting = true;
            self.move_cursor(off, ev.modifiers.shift, up, true, w, cx);
        }
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            let (off, up) = self.hit_test_position(ev.position);
            self.move_cursor(off, true, up, true, w, cx);
        } else {
            self.hover_link(ev.position, cx);
        }
    }

    /// Where `range` is drawn, one box per visual row.
    pub(crate) fn link_rects(&self, range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let (Some(bounds), Some(layout)) = (self.last_bounds, self.cached_layout()) else {
            return Vec::new();
        };
        layout.range_rects(bounds, self.scroll_x, range)
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }
}

impl EntityInputHandler for ComposerInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (adj, text) = draft_text_for_range(&self.draft, range_utf16, self.masked);
        *adjusted_range = Some(adj);
        Some(text)
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.screen_paste(item, cx) else {
            return;
        };
        match paste_clipboard(&mut self.draft, item, self.single_line, self.masked) {
            Some(PasteOutcome::Text(ch)) => self.finish_edit(ch, window, cx),
            Some(PasteOutcome::Image(m, b)) if let Some(cb) = &self.on_paste_image => cb(m, b, cx),
            _ => {}
        }
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.draft.units(self.draft.selection()),
            reversed: self.selection_reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.draft.mark.clone().map(|r| self.draft.units(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(cx);
        self.last_layout = None;
        self.reset_caret_blink();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ok = !self.single_line && !self.masked && !self.completion_open;
        let ch = insert_text(&mut self.draft, range_utf16, text, self.single_line, ok);
        self.finish_edit(ch, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = replace_and_mark_draft(
            &mut self.draft,
            self.single_line,
            range_utf16,
            new_text,
            new_selected_range,
        );
        self.finish_edit(changed, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.cached_layout()?;
        let range = self.draft.bytes(range_utf16);
        let row = layout.caret_row(range.start, self.upstream);
        Some(layout.row_rect(element_bounds, self.scroll_x, row, &range))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        let Some(layout) = self.cached_layout() else {
            return Vec::new();
        };
        let range = self.draft.bytes(range_utf16);
        if range.is_empty() {
            let row = layout.caret_row(range.start, self.upstream);
            return vec![layout.row_rect(element_bounds, self.scroll_x, row, &range)];
        }
        layout.range_rects(element_bounds, self.scroll_x, &range)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds.filter(|b| b.contains(&point))?;
        let layout = self.cached_layout()?;
        let (offset, _) = layout.hit_test(bounds, self.scroll_x, point);
        Some(self.draft.units(offset..offset).start)
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.draft.bytes(range_utf16);
        self.apply_selection(range.start, range.end, false, true, window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.draft.state.text.encode_utf16().count())
    }
}

pub(crate) fn input_wrapper() -> Div {
    div()
        .w_full()
        .min_w_0()
        .font_family(wings_ui::faces::body())
        .font_weight(Theme::weight_regular())
        .cursor(CursorStyle::IBeam)
}

impl Render for ComposerInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_focus_subs(window, cx);
        let theme = Theme::current(cx);
        let element = ComposerInputElement::new(cx.entity(), theme);
        // In a window the user is not working in, the caret rests.
        let focused = self.focus_handle.is_focused(window) && window.is_window_active();
        let active = should_blink_caret(focused, &self.draft.selection());
        let mut blink = self.caret_blink;
        blink.sync(self.blink_epoch, active, window, cx);
        self.caret_blink = blink;
        let content = element.with_caret_blink(blink.phase == CaretPhase::Blinking);
        let base = input_wrapper()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down));
        Self::attach_edit_actions(base, cx)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_context_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .id("composer-input")
            .role(gpui::Role::MultilineTextInput)
            .aria_label(wings_i18n::generated::strings::COMPOSER_MESSAGE)
            .on_hover(cx.listener(|input, over: &bool, _, cx| {
                if !*over {
                    input.leave_link(cx);
                }
            }))
            .child(content)
            .children(self.render_ref_overlays(&theme, cx))
    }
}

/// Returns the byte range of the logical (`\n`-delimited) line containing `offset`.
pub(crate) fn line_bounds(text: &str, offset: usize) -> Range<usize> {
    let clamped = text.floor_char_boundary(offset);
    let start = text[..clamped].rfind('\n').map_or(0, |i| i + 1);
    let end = text[clamped..]
        .find('\n')
        .map_or(text.len(), |i| clamped + i);
    start..end
}

#[cfg(test)]
#[path = "input_composition_tests.rs"]
mod composition_tests;
#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
