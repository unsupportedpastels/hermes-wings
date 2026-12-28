//! Text input, including input methods that compose text before it is final. The system sees the
//! line the caret is on, never the whole file.

use std::ops::Range;
use wings_ui::scale::px;

use gpui::{
    Bounds, ClipboardItem, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window,
    point, size,
};

use super::{CodeEditor, LINE_PX};

fn units(text: &str, byte: usize) -> usize {
    text[..text.floor_char_boundary(byte)]
        .encode_utf16()
        .count()
}

fn byte(text: &str, units: usize) -> usize {
    let mut seen = 0;
    for (i, c) in text.char_indices() {
        if seen >= units {
            return i;
        }
        seen += c.len_utf16();
    }
    text.len()
}

impl CodeEditor {
    fn caret_line(&self) -> &str {
        self.buffer.line(self.buffer.caret.0)
    }

    /// Puts `text` where the input method means: what it composes, the range it names, or the
    /// selection. Returns where the text starts.
    fn put(&mut self, range: Option<Range<usize>>, text: &str, composing: bool) -> usize {
        self.stale = true;
        self.upstream = false;
        self.goal = None;
        let line = self.buffer.caret.0;
        let continuing = self.marked.is_some();
        let bytes = self.marked.take().or_else(|| {
            let shown = self.caret_line();
            range.map(|r| byte(shown, r.start)..byte(shown, r.end))
        });
        let selection = bytes.map(|r| (line, r.start)..(line, r.end));
        let target = selection.unwrap_or_else(|| self.buffer.selection());
        let start = target.start.1;
        if (composing || continuing) && !text.contains(['\r', '\n']) {
            self.buffer.compose(target, text, continuing);
        } else if target != self.buffer.selection() {
            self.buffer.insert_at(target, text);
        } else {
            self.buffer.insert(text, true);
        }
        start
    }

    /// Some input methods ask for the candidate rectangle synchronously,
    /// before the frame queued by replace_and_mark_text_in_range has drawn.
    fn sync_rows(&mut self, window: &Window) {
        if self.stale || self.follow {
            self.rows = self.visible(self.bounds, self.wrap_width.is_some(), window);
        }
    }
}

impl EntityInputHandler for CodeEditor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let line = self.caret_line();
        let bytes = byte(line, range.start)..byte(line, range.end);
        *actual = Some(units(line, bytes.start)..units(line, bytes.end));
        Some(line.get(bytes)?.to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (line, at) = (self.caret_line(), self.buffer.caret.1);
        let near = self.buffer.anchor;
        let from = if near.0 == self.buffer.caret.0 {
            near.1
        } else {
            at
        };
        Some(UTF16Selection {
            range: units(line, from.min(at))..units(line, from.max(at)),
            reversed: at < from,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let (line, marked) = (self.caret_line(), self.marked.as_ref()?);
        Some(units(line, marked.start)..units(line, marked.end))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }
    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.edit(cx, |b| b.insert(&text, false));
        }
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locked {
            self.put(range, text, false);
            cx.emit(super::CodeEditorEvent::Changed);
        }
        self.moved(cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locked {
            let start = self.put(range, text, true);
            if !text.is_empty() && !text.contains(['\r', '\n']) {
                self.marked = Some(start..start + text.len());
                if let Some(selected) = selected {
                    let line = self.buffer.caret.0;
                    self.buffer
                        .place((line, start + byte(text, selected.start)), false);
                    self.buffer
                        .place((line, start + byte(text, selected.end)), true);
                }
            }
            cx.emit(super::CodeEditorEvent::Changed);
        }
        self.moved(cx);
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.sync_rows(window);
        let (line, col) = self.buffer.caret;
        let start = byte(self.caret_line(), range.start);
        let end = byte(self.caret_line(), range.end);
        let row = self
            .rows
            .iter()
            .find(|r| r.contains((line, start), self.upstream && start == col && start == end))?;
        let at = point(self.text_left() + row.x(start), row.top);
        let width = (row.x(end) - row.x(start)).max(px(1.));
        Some(Bounds::new(at, size(width, px(LINE_PX))))
    }
    fn character_index_for_point(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.sync_rows(window);
        let (_, (line, col)) = self.hit(at)?;
        (line == self.buffer.caret.0).then(|| units(self.buffer.line(line), col))
    }
}
