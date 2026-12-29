//! Keyboard shortcut resolution and masked-mode command filtering for [`crate::input::ComposerInput`].

use std::ops::Range;

use gpui::{App, ClipboardEntry, ClipboardItem, Context, Image, ImageFormat, Keystroke, Window};
use unicode_segmentation::UnicodeSegmentation;
use wings_protocol::core::attachments::MAX_IMAGE;

use crate::draft::{Draft, normalize};
use crate::input::{ComposerInput, line_bounds};
use crate::refs::{
    ascend_path_before_caret, auto_chip_on_space, chip_spans, delete_chip_before_caret,
};

/// Events emitted by [`crate::input::ComposerInput`] to its parent view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerInputEvent {
    Changed(String),
    Submit(String),
    Queue(String),
    Escape,
    FocusChanged(bool),
    AcceptSuggestion,
    DismissSuggestion,
    /// The Open pill of a link chip: its address, and whether to use the system browser.
    OpenLink(String, bool),
    /// The Open pill of a session chip: its unquoted `<id>` or `<profile>/<id>` value.
    OpenSession(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyCommand {
    SelectAll,
    Copy,
    Cut,
    Paste,
    History { redo: bool },
    TransposeChars,
    Yank,
    Submit,
    Newline,
    Tab,
    Escape,
    DeleteBackward { word: bool, line: bool },
    DeleteForward { word: bool, line: bool },
    MoveLeft { shift: bool, word: bool, line: bool },
    MoveRight { shift: bool, word: bool, line: bool },
    MoveUp { shift: bool, doc: bool },
    MoveDown { shift: bool, doc: bool },
    MoveHome { shift: bool, doc: bool },
    MoveEnd { shift: bool, doc: bool },
}

/// Returns `true` for unmodified `ArrowRight`, `End`, or `Tab`.
///
/// The keys of Hermes Desktop's `history-ghost.tsx` `isAcceptKey`. `Tab` counts only while a ghost
/// is painted, so a second one moves the focus on.
pub(crate) fn is_history_ghost_accept_key(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    matches!(ks.key.as_str(), "right" | "end" | "tab")
        && !m.platform
        && !m.control
        && !m.alt
        && !m.shift
        && !m.function
}

/// Returns `false` for clipboard-export commands (`Copy`, `Cut`) while `masked` is `true`.
pub(crate) const fn command_allowed_when_masked(cmd: KeyCommand, masked: bool) -> bool {
    !(masked && matches!(cmd, KeyCommand::Copy | KeyCommand::Cut))
}

/// Resolves `ks` into an editing [`KeyCommand`] for the current target platform.
pub(crate) fn resolve_key_command(ks: &Keystroke, single_line: bool) -> Option<KeyCommand> {
    resolve_key_command_for(ks, single_line, cfg!(target_os = "macos"))
}

/// Resolves `ks` into an editing [`KeyCommand`] for either macOS (`is_macos == true`,
/// enabling `Ctrl+A/E/B/F/D/H/K/T/U/W/Y` bindings) or non-macOS platforms.
pub(crate) fn resolve_key_command_for(
    ks: &Keystroke,
    single_line: bool,
    is_macos: bool,
) -> Option<KeyCommand> {
    let m = ks.modifiers;
    let cmd = m.platform || m.control;
    let shift = m.shift;
    let line = m.platform;
    let word = m.alt || (m.control && !line);
    if is_macos && m.control && !m.platform && !m.alt && !shift {
        match ks.key.to_ascii_lowercase().as_str() {
            "a" => {
                return Some(KeyCommand::MoveHome {
                    shift: false,
                    doc: false,
                });
            }
            "e" => {
                return Some(KeyCommand::MoveEnd {
                    shift: false,
                    doc: false,
                });
            }
            "b" => {
                return Some(KeyCommand::MoveLeft {
                    shift: false,
                    word: false,
                    line: false,
                });
            }
            "f" => {
                return Some(KeyCommand::MoveRight {
                    shift: false,
                    word: false,
                    line: false,
                });
            }
            "d" => {
                return Some(KeyCommand::DeleteForward {
                    word: false,
                    line: false,
                });
            }
            "h" => {
                return Some(KeyCommand::DeleteBackward {
                    word: false,
                    line: false,
                });
            }
            "k" => {
                return Some(KeyCommand::DeleteForward {
                    word: false,
                    line: true,
                });
            }
            "u" => {
                return Some(KeyCommand::DeleteBackward {
                    word: false,
                    line: true,
                });
            }
            "w" => {
                return Some(KeyCommand::DeleteBackward {
                    word: true,
                    line: false,
                });
            }
            "t" => return Some(KeyCommand::TransposeChars),
            "y" => return Some(KeyCommand::Yank),
            _ => {}
        }
    }
    if cmd && !m.alt {
        match ks.key.to_ascii_lowercase().as_str() {
            "a" if !shift => return Some(KeyCommand::SelectAll),
            "c" if !shift => return Some(KeyCommand::Copy),
            "x" if !shift => return Some(KeyCommand::Cut),
            "v" if !shift => return Some(KeyCommand::Paste),
            "z" => return Some(KeyCommand::History { redo: shift }),
            "y" if !shift && m.control && !is_macos && !m.platform => {
                return Some(KeyCommand::History { redo: true });
            }
            _ => {}
        }
    }
    Some(match ks.key.as_str() {
        "enter" if single_line || !shift => KeyCommand::Submit,
        "enter" => KeyCommand::Newline,
        "tab" if !cmd && !m.alt && !shift && !m.function => KeyCommand::Tab,
        "escape" => KeyCommand::Escape,
        "backspace" => KeyCommand::DeleteBackward { word, line },
        "delete" => KeyCommand::DeleteForward { word, line },
        "left" => KeyCommand::MoveLeft { shift, word, line },
        "right" => KeyCommand::MoveRight { shift, word, line },
        "up" => KeyCommand::MoveUp { shift, doc: line },
        "down" => KeyCommand::MoveDown { shift, doc: line },
        "home" => KeyCommand::MoveHome { shift, doc: cmd },
        "end" => KeyCommand::MoveEnd { shift, doc: cmd },
        _ => return None,
    })
}

/// Upper bound (bytes) on the per-thread macOS kill buffer shared by `Ctrl+K/U/W` and `Ctrl+Y`.
const MAX_KILL_BYTES: usize = 1024 * 1024;

thread_local! {
    static KILL_BUFFER: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Returns `true` for macOS kill chords (`Ctrl+K`, `Ctrl+U`, `Ctrl+W`) that feed `Ctrl+Y`.
pub(crate) fn is_mac_kill_keystroke_for(ks: &Keystroke, unmasked: bool, is_macos: bool) -> bool {
    let m = ks.modifiers;
    unmasked
        && is_macos
        && m.control
        && !m.platform
        && !m.alt
        && !m.shift
        && matches!(ks.key.to_ascii_lowercase().as_str(), "k" | "u" | "w")
}

pub(crate) fn is_mac_kill_keystroke(ks: &Keystroke, unmasked: bool) -> bool {
    is_mac_kill_keystroke_for(ks, unmasked, cfg!(target_os = "macos"))
}

/// Stores `text` in the bounded kill buffer (ignored when empty or oversized).
pub(crate) fn record_kill(text: &str) {
    if !text.is_empty() && text.len() <= MAX_KILL_BYTES {
        KILL_BUFFER.with(|buf| text.clone_into(&mut buf.borrow_mut()));
    }
}

pub(crate) fn killed_text() -> String {
    KILL_BUFFER.with(|buf| buf.borrow().clone())
}

#[cfg(test)]
pub(crate) fn clear_kill_buffer() {
    KILL_BUFFER.with(|buf| buf.borrow_mut().clear());
}

fn delete_backward_range(
    draft: &Draft,
    word: bool,
    line: bool,
    chip_aware: bool,
) -> Option<(Range<usize>, Option<String>)> {
    let sel = draft.selection();
    if !sel.is_empty() {
        return Some((sel, None));
    }
    let head = draft.state.text.floor_char_boundary(draft.state.head);
    if head == 0 {
        return None;
    }
    if line {
        let start = line_bounds(&draft.state.text, head).start;
        let range = if start == head {
            head - 1..head
        } else {
            start..head
        };
        return Some((range, None));
    }
    if !word && chip_aware && draft.mark.is_none() {
        if let Some(range) = delete_chip_before_caret(&draft.state.text, head) {
            return Some((range, None));
        }
        if let Some((range, replacement)) = ascend_path_before_caret(&draft.state.text, head) {
            return Some((range, Some(replacement)));
        }
    }
    let mut prev = draft.previous(word);
    if chip_aware
        && let Some(chip) =
            crate::ref_display::around_chip(&draft.state.text, draft.mark.as_ref(), None, prev)
    {
        prev = chip.start.min(head);
    }
    (prev != head).then_some((prev..head, None))
}

fn delete_forward_range(
    draft: &Draft,
    word: bool,
    line: bool,
    chip_aware: bool,
) -> Option<Range<usize>> {
    let sel = draft.selection();
    if !sel.is_empty() {
        return Some(sel);
    }
    let head = draft.state.text.floor_char_boundary(draft.state.head);
    if head >= draft.state.text.len() {
        return None;
    }
    let mut end = if line {
        let edge = line_bounds(&draft.state.text, head).end;
        if edge == head { head + 1 } else { edge }
    } else {
        draft.next(word)
    };
    if chip_aware
        && let Some(chip) =
            crate::ref_display::around_chip(&draft.state.text, draft.mark.as_ref(), None, end)
    {
        end = chip.end.max(head);
    }
    (end != head).then_some(head..end)
}

/// Deletes backward from the current selection or caret inside `draft`.
pub(crate) fn delete_backward(draft: &mut Draft, word: bool, line: bool, chip_aware: bool) -> bool {
    let Some((range, replacement)) = delete_backward_range(draft, word, line, chip_aware) else {
        return false;
    };
    draft.replace(
        range,
        replacement.as_deref().unwrap_or(""),
        false,
        None,
        false,
    )
}

/// Deletes forward from the current selection or caret inside `draft`.
#[cfg(test)]
pub(crate) fn delete_forward(draft: &mut Draft, word: bool, line: bool) -> bool {
    let Some(range) = delete_forward_range(draft, word, line, false) else {
        return false;
    };
    draft.replace(range, "", false, None, false)
}

/// Deletes backward or forward, saving the removed slice to the macOS kill buffer when `save_kill`.
pub(crate) fn delete_with_kill(
    draft: &mut Draft,
    forward: bool,
    word: bool,
    line: bool,
    chip_aware: bool,
    save_kill: bool,
) -> bool {
    let (range, replacement) = if forward {
        let Some(r) = delete_forward_range(draft, word, line, chip_aware) else {
            return false;
        };
        (r, None)
    } else {
        let Some(found) = delete_backward_range(draft, word, line, chip_aware) else {
            return false;
        };
        found
    };
    if save_kill
        && replacement.is_none()
        && let Some(removed) = draft.state.text.get(range.clone())
    {
        record_kill(removed);
    }
    draft.replace(
        range,
        replacement.as_deref().unwrap_or(""),
        false,
        None,
        false,
    )
}

/// Swaps the two grapheme clusters straddling the caret (or preceding it at line end), matching
/// macOS `transpose:` (`Ctrl+T`). Returns `true` when the buffer text changed.
pub(crate) fn transpose_chars(draft: &mut Draft) -> bool {
    if !draft.selection().is_empty() {
        return false;
    }
    let head = draft.state.text.floor_char_boundary(draft.state.head);
    let line = line_bounds(&draft.state.text, head);
    if head <= line.start {
        return false;
    }
    let before = &draft.state.text[line.start..head];
    let (a_start, mid, b_end) = if head < line.end {
        let Some((i, _)) = before.grapheme_indices(true).next_back() else {
            return false;
        };
        let Some(next) = draft.state.text[head..line.end].graphemes(true).next() else {
            return false;
        };
        (line.start + i, head, head + next.len())
    } else {
        let mut iter = before.grapheme_indices(true).rev();
        let Some((b_rel, _)) = iter.next() else {
            return false;
        };
        let Some((a_rel, _)) = iter.next() else {
            return false;
        };
        (line.start + a_rel, line.start + b_rel, head)
    };
    let first = &draft.state.text[a_start..mid];
    let second = &draft.state.text[mid..b_end];
    if first == second {
        draft.select(b_end, b_end);
        return false;
    }
    let mut swapped = String::with_capacity(b_end - a_start);
    swapped.push_str(second);
    swapped.push_str(first);
    draft.replace(a_start..b_end, &swapped, false, None, false)
}

/// Returns `true` for unmodified editing commands owned by an open completion popover.
pub(crate) const fn is_completion_owned_command(cmd: KeyCommand) -> bool {
    matches!(
        cmd,
        KeyCommand::Submit
            | KeyCommand::Tab
            | KeyCommand::Escape
            | KeyCommand::MoveUp {
                shift: false,
                doc: false,
            }
            | KeyCommand::MoveDown {
                shift: false,
                doc: false,
            }
    )
}

/// Returns `true` for unmodified vertical arrows that stay with the IME rather
/// than jumping out of a marked single-line query or list-backed field.
pub(crate) const fn is_marked_vertical_key(cmd: KeyCommand, guarded: bool) -> bool {
    guarded
        && matches!(
            cmd,
            KeyCommand::MoveUp {
                shift: false,
                doc: false,
            } | KeyCommand::MoveDown {
                shift: false,
                doc: false,
            }
        )
}

/// Keeps keyboard-driven selection changes inside the active IME mark.
/// Returns `None` when the clamped selection leaves an active composition unchanged.
pub(crate) fn clamp_marked_selection(
    draft: &Draft,
    target: usize,
    extend: bool,
) -> Option<(usize, usize)> {
    let mut base = if extend { draft.state.anchor } else { target };
    let mut head = target;
    if draft.mark.is_some() {
        let mark = draft.target(None);
        base = base.clamp(mark.start, mark.end);
        head = head.clamp(mark.start, mark.end);
        if base == draft.state.anchor && head == draft.state.head {
            return None;
        }
    }
    Some((base, head))
}

/// Moves `offset` one logical (`\n`-delimited) line in `delta`'s direction, preserving grapheme column.
pub(crate) fn move_vertical_logical(text: &str, offset: usize, delta: isize) -> usize {
    let clamped = text.floor_char_boundary(offset);
    let current = line_bounds(text, clamped);
    let col = text[current.start..clamped.min(current.end)]
        .graphemes(true)
        .count();
    let target_line = if delta < 0 {
        if current.start == 0 {
            return 0;
        }
        line_bounds(text, current.start - 1)
    } else {
        if current.end >= text.len() {
            return text.len();
        }
        line_bounds(text, current.end + 1)
    };
    let slice = &text[target_line.clone()];
    slice
        .grapheme_indices(true)
        .nth(col)
        .map_or(target_line.end, |(i, _)| target_line.start + i)
}

/// Returns the clamped UTF-16 range and slice text, masking with one `'•'` per UTF-16 unit.
pub(crate) fn draft_text_for_range(d: &Draft, r: Range<usize>, m: bool) -> (Range<usize>, String) {
    let range = d.bytes(r);
    let adj = d.units(range.clone());
    let text = if m {
        "•".repeat(adj.len())
    } else {
        d.state.text[range].to_owned()
    };
    (adj, text)
}

/// Takes a paste over; `true` means the text must not be inserted.
pub(crate) type PasteTextHandler = Box<dyn Fn(&str, &mut App) -> bool>;

impl ComposerInput {
    pub(crate) fn run_delete_key(
        &mut self,
        ks: &Keystroke,
        forward: bool,
        word: bool,
        line: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let unmasked = !self.is_masked();
        let chip = !self.single_line && unmasked;
        let kill = is_mac_kill_keystroke(ks, unmasked);
        if delete_with_kill(&mut self.draft, forward, word, line, chip, kill) {
            self.finish_edit(true, window, cx);
        }
    }

    pub(crate) fn run_mac_transpose(&mut self, window: &Window, cx: &mut Context<Self>) {
        let changed = transpose_chars(&mut self.draft);
        self.finish_edit(changed, window, cx);
    }

    pub(crate) fn run_mac_yank(&mut self, window: &Window, cx: &mut Context<Self>) {
        let text = killed_text();
        if !text.is_empty() && paste_text(&mut self.draft, &text, self.single_line) {
            self.finish_edit(true, window, cx);
        }
    }

    /// Moves the selection for a keyboard navigation command, keeping it inside any active mark.
    pub(crate) fn move_key(
        &mut self,
        target: usize,
        extend: bool,
        upstream: bool,
        clear_goal_x: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((anchor, head)) = clamp_marked_selection(&self.draft, target, extend) {
            self.apply_selection(anchor, head, upstream, clear_goal_x, window, cx);
        }
    }

    /// Enables or disables inline prompt-suggestion handling for empty unmasked multiline inputs.
    pub fn set_prompt_suggestion(&mut self, active: bool, cx: &mut Context<Self>) {
        let next = active && !self.single_line && !self.masked;
        if self.prompt_suggestion != next {
            self.prompt_suggestion = next;
            cx.notify();
        }
    }

    /// Inserts `text` as a standalone undoable edit without emitting [`ComposerInputEvent::Changed`].
    pub fn insert_undoable(
        &mut self,
        text: &str,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !paste_text(&mut self.draft, text, self.single_line) {
            return false;
        }
        self.prompt_history.reset_cursor();
        self.upstream = false;
        self.goal_x = None;
        self.last_layout = None;
        self.reset_caret_blink();
        if let Some(window) = window {
            window.notify_text_input_changed(&self.focus_handle);
        }
        cx.notify();
        true
    }

    /// Registers the message box's rules for pasted text: `f` may turn it into an attachment, and
    /// what is inserted loses the blank lines around it (`handlePaste` in `composer/index.tsx`).
    pub fn set_on_paste_text(&mut self, f: impl Fn(&str, &mut App) -> bool + 'static) {
        self.on_paste_text = Some(Box::new(f));
    }

    /// The text to insert for `item`, or `None` when nothing is left to do.
    pub(crate) fn screen_paste(&self, item: ClipboardItem, cx: &mut App) -> Option<ClipboardItem> {
        let Some(takes) = &self.on_paste_text else {
            return Some(item);
        };
        let Some(text) = item.text().filter(|text| !text.is_empty()) else {
            return Some(item);
        };
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Some(link) = link_over_selection(&self.draft, text) {
            return Some(ClipboardItem::new_string(link));
        }
        (!takes(text, cx)).then(|| ClipboardItem::new_string(text.to_owned()))
    }
}

/// `[selected](url)` when `pasted` is exactly one web address and words are selected.
fn link_over_selection(draft: &Draft, pasted: &str) -> Option<String> {
    let bare = pasted.strip_prefix('<').and_then(|t| t.strip_suffix('>'));
    let url = bare.map_or(pasted, str::trim);
    let scheme = url.find("://")?;
    let web = ["http", "https"]
        .iter()
        .any(|s| url[..scheme].eq_ignore_ascii_case(s));
    let host = url[scheme + 3..].starts_with(|c: char| c.is_alphanumeric() || c == '[');
    let prose = url.contains(|c: char| c.is_whitespace() || "<>[]{}\"'`".contains(c))
        || url.ends_with([',', '.', ';', ':', '!', '?'])
        || url.ends_with(')') && url.matches(')').count() > url.matches('(').count();
    let selected = draft.selection();
    let label = draft.state.text.get(selected.clone())?;
    let chip = chip_spans(&draft.state.text)
        .iter()
        .any(|chip| chip.range.start < selected.end && selected.start < chip.range.end);
    if !web || !host || prose || chip || label.contains('\n') || label.trim().is_empty() {
        return None;
    }
    let mut words = String::new();
    for word in label.split_whitespace() {
        words.push_str(if words.is_empty() { "" } else { " " });
        words.push_str(word);
    }
    let words = words
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    Some(format!("[{words}]({url})"))
}

/// Inserts typed text into `draft`, auto-chipping a preceding bare URL or `@path/to/item` on
/// plain Space when `chip_aware` holds (matching Desktop `composer/index.tsx:1166`).
pub(crate) fn insert_text(
    draft: &mut Draft,
    range_utf16: Option<Range<usize>>,
    text: &str,
    single_line: bool,
    chip_aware: bool,
) -> bool {
    if chip_aware
        && text == " "
        && range_utf16.is_none()
        && draft.mark.is_none()
        && draft.selection().is_empty()
        && let Some((range, replacement)) = auto_chip_on_space(&draft.state.text, draft.state.head)
    {
        return draft.replace(range, &replacement, false, None, false);
    }
    replace_input(draft, range_utf16, text, single_line, true)
}

/// Inserts sanitized clipboard text as its own undoable edit (never merged into typing bursts).
pub(crate) fn paste_text(draft: &mut Draft, text: &str, single_line: bool) -> bool {
    replace_input(draft, None, text, single_line, false)
}

fn replace_input(
    draft: &mut Draft,
    range_utf16: Option<Range<usize>>,
    text: &str,
    single_line: bool,
    typing: bool,
) -> bool {
    let target = draft.target(range_utf16);
    if !single_line && draft.mark.is_some() {
        return draft.commit_mark(target, text);
    }
    let sanitized = sanitize_for_mode(text, single_line);
    draft.replace(target, &sanitized, false, None, typing)
}

pub(crate) fn replace_and_mark_draft(
    draft: &mut Draft,
    single_line: bool,
    range_utf16: Option<Range<usize>>,
    new_text: &str,
    sel: Option<Range<usize>>,
) -> bool {
    if new_text.is_empty() && draft.mark.is_some() {
        return replace_input(draft, range_utf16, "", single_line, false);
    }
    let raw = single_line.then(|| sanitize_for_mode(new_text, true));
    let sel = if single_line && new_text.contains('\r') {
        sel.map(|r| {
            crate::input_element::remap_crlf_u16(new_text, r.start)
                ..crate::input_element::remap_crlf_u16(new_text, r.end)
        })
    } else {
        sel
    };
    let target = draft.target(range_utf16);
    draft.replace(target, raw.as_deref().unwrap_or(new_text), true, sel, false)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PasteOutcome {
    Text(bool),
    Image(&'static str, Vec<u8>),
}

/// Applies clipboard text to `draft`, or returns a raster image truncated to `MAX_IMAGE + 1`.
pub(crate) fn paste_clipboard(
    draft: &mut Draft,
    item: ClipboardItem,
    single_line: bool,
    masked: bool,
) -> Option<PasteOutcome> {
    if let Some(text) = item.text().filter(|t| !t.is_empty()) {
        return Some(PasteOutcome::Text(paste_text(draft, &text, single_line)));
    }
    if masked || single_line {
        return None;
    }
    take_raster_image(item).map(|(mime, bytes)| PasteOutcome::Image(mime, bytes))
}

/// PNG, JPEG, WebP, GIF, and on Windows the bitmap many programs offer, which the app converts.
pub fn is_supported_raster(img: &Image) -> bool {
    use ImageFormat as F;
    (matches!(img.format, F::Png | F::Jpeg | F::Webp | F::Gif)
        || cfg!(windows) && img.format == F::Bmp)
        && !img.bytes.is_empty()
}

/// Returns `true` when the clipboard holds a picture that [`is_supported_raster`].
pub fn has_raster_image(item: &ClipboardItem) -> bool {
    item.entries()
        .iter()
        .any(|e| matches!(e, ClipboardEntry::Image(img) if is_supported_raster(img)))
}

/// Extracts the first supported raster image as `(mime, bytes)`, truncated to `MAX_IMAGE + 1`.
pub fn take_raster_image(item: ClipboardItem) -> Option<(&'static str, Vec<u8>)> {
    item.into_entries().find_map(|entry| {
        let ClipboardEntry::Image(mut img) = entry else {
            return None;
        };
        is_supported_raster(&img).then(|| {
            // Truncate in place without cloning so oversized pastes still trigger the size toast.
            // A bitmap is far larger than the PNG made of it.
            if img.format != ImageFormat::Bmp {
                img.bytes.truncate(MAX_IMAGE + 1);
            }
            (img.format.mime_type(), img.bytes)
        })
    })
}

/// Normalizes line endings and collapses newlines to spaces in single-line mode.
pub(crate) fn sanitize_for_mode(text: &str, single_line: bool) -> String {
    let n = normalize(text);
    if single_line { n.replace('\n', " ") } else { n }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Context, EntityInputHandler, IntoElement, Render, Window, div};

    use crate::input::ComposerInput;

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn space_auto_chips_url_and_path_with_single_undo_and_guards(cx: &mut gpui::TestAppContext) {
        let win = cx.add_window(|_, _| Host);
        win.update(cx, |_, window, cx| {
            let input = cx.new(|cx| ComposerInput::new("Type...", false, cx));
            input.update(cx, |i, cx| {
                i.replace_text_in_range(None, "see https://hermes.example/doc", window, cx);
                i.replace_text_in_range(None, " ", window, cx);
                assert_eq!(i.text(), "see @url:https://hermes.example/doc ");
                assert!(i.draft.history(false));
                assert_eq!(i.text(), "see https://hermes.example/doc");

                i.set_text("open @src/main.rs", cx);
                i.replace_text_in_range(None, " ", window, cx);
                assert_eq!(i.text(), "open @file:src/main.rs ");

                // Suppressed while a completion popover is open or with a non-empty selection.
                i.set_text("@src/main.rs", cx);
                i.set_completion_open(true);
                i.replace_text_in_range(None, " ", window, cx);
                assert_eq!(i.text(), "@src/main.rs ");
                i.set_completion_open(false);

                // Suppressed when single-line or masked.
                i.set_text("https://hermes.example/x", cx);
                i.single_line = true;
                i.replace_text_in_range(None, " ", window, cx);
                assert_eq!(i.text(), "https://hermes.example/x ");
                i.single_line = false;

                i.set_text("https://hermes.example/y", cx);
                i.set_masked(true);
                i.replace_text_in_range(None, " ", window, cx);
                assert_eq!(i.text(), "https://hermes.example/y ");
            });
        })
        .unwrap();
    }
}

#[cfg(test)]
#[path = "input_mac_keys_tests.rs"]
mod mac_keys_tests;
