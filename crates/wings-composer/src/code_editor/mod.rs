//! A small plain-text editor for source files: line numbers, selection, and undo.
//!
//! Only the lines on screen are laid out, so a file of any length stays quick to type in.

mod buffer;
mod geometry;
mod ime;
#[cfg(test)]
mod tests;
mod viewport;
#[cfg(test)]
mod wrap_tests;

use std::ops::Range;
use std::time::Duration;
use wings_ui::scale::px;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler,
    EventEmitter, FocusHandle, Focusable, HighlightStyle, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ScrollEvent, ShapedLine, SharedString, Styled, Subscription, Task, TextAlign,
    TextRun, Window, canvas, div, fill, font, point, size,
};
use wings_ui::Theme;
use wings_ui::theme::FONT_MONO;

use self::buffer::{Buffer, Move, Pos};
use self::geometry::{Display, Row};
use crate::edit_menu::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use crate::input_keys::{killed_text, record_kill};

/// Height of a line; the same as in the preview this editor takes the place of.
pub const LINE_PX: f32 = 20.0;
/// Text size (`0.7rem`).
pub const TEXT_PX: f32 = 11.2;
/// Room between the numbers and the text.
pub const INSET_PX: f32 = 10.0;
const GUTTER_MIN_PX: f32 = 36.0;
const DIGIT_PX: f32 = 7.0;
const CARET_PX: f32 = 1.5;
const TAB: usize = 4;
/// Longest part of a line that is drawn.
const MAX_SHOWN: usize = 10_000;
const BLINK: Duration = Duration::from_millis(530);
/// Lines kept in sight above and below the caret.
const MARGIN: f32 = 1.0;

/// Width of the column of line numbers for a text of `lines` lines.
pub fn gutter_px(lines: usize) -> f32 {
    let digits = lines.max(1).ilog10() + 1;
    (digits as f32 * DIGIT_PX + 14.0).max(GUTTER_MIN_PX)
}

/// The styled parts of a text.
pub type Styles = Vec<(Range<usize>, HighlightStyle)>;
type Colorer = Box<dyn Fn(&str, &Theme) -> Option<Styles>>;

/// Longest text that is colored while it is typed.
const MAX_COLOR_BYTES: usize = 256 * 1024;

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeEditorEvent {
    Changed,
    Save,
    Cancel,
}

/// What one frame paints.
struct Frame {
    fills: Vec<(Bounds<Pixels>, Hsla)>,
    rows: Vec<Row>,
    caret: Option<Bounds<Pixels>>,
}

/// An editor over one text.
pub struct CodeEditor {
    buffer: Buffer,
    focus: FocusHandle,
    theme: Theme,
    /// First visible logical byte, horizontal scroll and clipped pixels of that row.
    anchor: Pos,
    scroll: Point<Pixels>,
    bounds: Bounds<Pixels>,
    wrap_width: Option<Pixels>,
    scale: (u32, u16, u32, wings_ui::direction::TextDirection),
    goal: Option<Pixels>,
    upstream: bool,
    thumb: Option<Bounds<Pixels>>,
    drag: Option<Pixels>,
    jump: Option<f32>,
    /// Width of the widest line drawn so far.
    widest: Pixels,
    rows: Vec<Row>,
    /// Bytes of the caret's line an input method is still composing.
    marked: Option<Range<usize>>,
    selecting: bool,
    /// Scroll to the caret in the next frame.
    follow: bool,
    /// Typing waits, as while the text is being saved.
    locked: bool,
    blink: bool,
    blinker: Option<Task<()>>,
    colorer: Option<Colorer>,
    /// The styled parts of every line, found again after a change.
    colors: Vec<Styles>,
    stale: bool,
    _focus: [Subscription; 2],
}

impl EventEmitter<CodeEditorEvent> for CodeEditor {}

impl Focusable for CodeEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn run(len: usize, color: Hsla) -> TextRun {
    TextRun {
        len,
        font: font(FONT_MONO),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn shape(text: String, runs: &[TextRun], window: &Window) -> ShapedLine {
    let system = window.text_system();
    system.shape_line(SharedString::from(text), px(TEXT_PX), runs, None)
}

impl CodeEditor {
    pub fn new(text: &str, theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = wings_ui::text_focus::mark(cx.focus_handle(), cx);
        let watch = [
            cx.on_focus(&focus, window, |editor, _, cx| editor.set_focused(true, cx)),
            cx.on_blur(&focus, window, |editor, _, cx| {
                editor.set_focused(false, cx)
            }),
        ];
        Self {
            buffer: Buffer::new(text),
            focus,
            theme,
            anchor: (0, 0),
            scroll: Point::default(),
            wrap_width: None,
            scale: wings_ui::scale::cache_key(),
            goal: None,
            upstream: false,
            thumb: None,
            drag: None,
            jump: None,
            bounds: Bounds::default(),
            widest: px(0.0),
            rows: Vec::new(),
            marked: None,
            selecting: false,
            follow: false,
            locked: false,
            blink: true,
            blinker: None,
            colorer: None,
            colors: Vec::new(),
            stale: false,
            _focus: watch,
        }
    }

    /// The whole text, with every untouched line ending as it was.
    pub fn text(&self) -> String {
        self.buffer.text()
    }
    /// Whether the text is exactly `other`.
    pub fn is_text(&self, other: &str) -> bool {
        self.buffer.is_text(other)
    }
    /// Lets text go in or not.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }
    pub fn set_theme(&mut self, theme: Theme) {
        self.stale |= self.theme != theme;
        self.theme = theme;
    }
    /// Colors the text with what `colorer` finds in it.
    pub fn set_colors(&mut self, colorer: impl Fn(&str, &Theme) -> Option<Styles> + 'static) {
        self.colorer = Some(Box::new(colorer));
        self.stale = true;
    }
    fn color(&mut self) {
        self.colors.clear();
        let Some(colorer) = self.colorer.as_ref() else {
            return;
        };
        if self.buffer.len() > MAX_COLOR_BYTES {
            return;
        }
        let found = colorer(&self.buffer.text(), &self.theme).unwrap_or_default();
        self.colors = self.buffer.by_line(found);
    }
    /// Starts at `line`, as when the preview was scrolled there.
    pub fn show_line(&mut self, line: usize) {
        self.buffer.place((line, 0), false);
        self.anchor = self.buffer.caret;
        self.scroll.y = px(0.);
        self.upstream = false;
        self.goal = None;
    }
    /// Takes a whole new text, forgetting what could be undone.
    pub fn replace_all(&mut self, text: &str, cx: &mut Context<Self>) {
        let caret = self.buffer.caret;
        self.buffer = Buffer::new(text);
        self.buffer.place(caret, false);
        self.upstream = false;
        (self.marked, self.stale) = (None, true);
        self.moved(cx);
    }
    /// How many lines are on screen.
    #[cfg(test)]
    fn drawn(&self) -> usize {
        self.rows.len()
    }

    fn set_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.blink = true;
        self.blinker = focused.then(|| {
            cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    let alive = weak.update(cx, |editor, cx| {
                        editor.blink = !editor.blink;
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        (self.follow, self.blink) = (true, true);
        cx.notify();
    }

    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Buffer)) {
        if !self.locked {
            change(&mut self.buffer);
            self.upstream = false;
            (self.marked, self.stale) = (None, true);
            cx.emit(CodeEditorEvent::Changed);
        }
        self.moved(cx);
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if !self.buffer.has_selection() {
            // As in other editors, without a selection the whole line is meant.
            self.marked = None;
            self.buffer.select_line(self.buffer.caret.0);
        }
        let text = self.buffer.slice(self.buffer.selection());
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if cut {
            self.edit(cx, |b| b.insert("", false));
        }
        self.moved(cx);
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.upstream = false;
        self.goal = None;
        self.marked = None;
        self.buffer.select_all();
        (self.blink, self.follow) = (true, false);
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.edit(cx, |b| b.insert(&text, false));
        }
    }

    fn kill_to(&mut self, to: Move, cx: &mut Context<Self>) {
        let mut killed = String::new();
        self.edit(cx, |b| killed = b.delete_returning(to));
        if !killed.is_empty() {
            record_kill(&killed);
        }
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.on_key_for(e, cfg!(target_os = "macos"), window, cx);
    }

    pub(crate) fn on_key_for(
        &mut self,
        e: &KeyDownEvent,
        mac: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (key, m) = (e.keystroke.key.as_str(), e.keystroke.modifiers);
        let (main, word) = if mac {
            (m.platform && !m.control, m.alt)
        } else {
            (m.control && !m.platform && !m.alt, m.control)
        };
        let mac_ctrl = mac && m.control && !m.platform && !m.alt && !m.function;
        if self.marked.is_some() && !main && !mac_ctrl {
            // The input method decides what the key means.
            return;
        }
        let page = (self.bounds.size.height / px(LINE_PX)).floor().max(2.0) as usize - 1;
        let step = match key {
            "left" if mac && main => Some(Move::LineStart),
            "right" if mac && main => Some(Move::LineEnd),
            "up" if mac && main => Some(Move::Start),
            "down" if mac && main => Some(Move::End),
            "left" if word => Some(Move::WordLeft),
            "right" if word => Some(Move::WordRight),
            "left" => Some(Move::Left),
            "right" => Some(Move::Right),
            "up" => Some(Move::Up(1)),
            "down" => Some(Move::Down(1)),
            "pageup" => Some(Move::Up(page)),
            "pagedown" => Some(Move::Down(page)),
            "home" if main => Some(Move::Start),
            "end" if main => Some(Move::End),
            "home" => Some(Move::LineStart),
            "end" => Some(Move::LineEnd),
            "a" if mac_ctrl => Some(Move::LineStart),
            "e" if mac_ctrl => Some(Move::LineEnd),
            "b" if mac_ctrl => Some(Move::Left),
            "f" if mac_ctrl => Some(Move::Right),
            "p" if mac_ctrl => Some(Move::Up(1)),
            "n" if mac_ctrl => Some(Move::Down(1)),
            _ => None,
        };
        if let Some(step) = step {
            cx.stop_propagation();
            self.marked = None;
            self.navigate(step, m.shift, window);
            return self.moved(cx);
        }
        match key {
            "s" | "enter" if main => cx.emit(CodeEditorEvent::Save),
            "escape" => cx.emit(CodeEditorEvent::Cancel),
            "a" if main => self.select_all(cx),
            "c" | "x" if main => self.copy(key == "x", cx),
            "v" if main => self.paste(cx),
            "z" if main && m.shift => self.edit(cx, |b| b.redo()),
            "z" if main => self.edit(cx, |b| b.undo()),
            "y" if main && !mac => self.edit(cx, |b| b.redo()),
            "d" if mac_ctrl => self.edit(cx, |b| b.delete(Move::Right)),
            "h" if mac_ctrl => self.edit(cx, |b| b.delete(Move::Left)),
            "k" if mac_ctrl => self.kill_to(Move::LineEnd, cx),
            "u" if mac_ctrl => self.kill_to(Move::LineStart, cx),
            "w" if mac_ctrl => self.kill_to(Move::WordLeft, cx),
            "t" if mac_ctrl => self.edit(cx, Buffer::transpose_chars),
            "y" if mac_ctrl => {
                let text = killed_text();
                if !text.is_empty() {
                    self.edit(cx, |b| b.insert(&text, false));
                }
            }
            "enter" => self.edit(cx, Buffer::new_line),
            "tab" if !main && !m.alt => self.edit(cx, |b| b.indent(m.shift)),
            "backspace" => {
                let to = match (mac && main, word) {
                    (true, _) => Move::LineStart,
                    (_, true) => Move::WordLeft,
                    _ => Move::Left,
                };
                self.edit(cx, |b| b.delete(to));
            }
            "delete" => {
                let to = if word { Move::WordRight } else { Move::Right };
                self.edit(cx, |b| b.delete(to));
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn gutter(&self) -> Pixels {
        px(gutter_px(self.buffer.count()))
    }

    fn text_left(&self) -> Pixels {
        self.bounds.left() + self.gutter() + px(INSET_PX) - self.scroll.x
    }

    fn hit(&self, at: Point<Pixels>) -> Option<(&Row, Pos)> {
        let index = self
            .rows
            .partition_point(|row| row.top <= at.y)
            .saturating_sub(1);
        let row = self.rows.get(index)?;
        Some((row, row.hit(at.x - self.text_left())))
    }

    fn point_at(&mut self, at: Point<Pixels>) -> Pos {
        let Some((row, pos)) = self.hit(at) else {
            return self.buffer.caret;
        };
        self.upstream = !row.final_part() && pos == row.end();
        self.goal = None;
        pos
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        if let Some(thumb) = self.thumb.filter(|t| t.contains(&e.position)) {
            self.drag = Some(e.position.y - thumb.top());
            return;
        }
        let at = self.point_at(e.position);
        match e.click_count {
            2 => self.buffer.select_word(at),
            n if n > 2 => self.buffer.select_line(at.0),
            _ => self.buffer.place(at, e.modifiers.shift),
        }
        (self.selecting, self.marked) = (e.click_count == 1, None);
        self.moved(cx);
    }

    fn on_context_mouse_down(
        &mut self,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked {
            return;
        }
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        if !self.buffer.has_selection() {
            let at = self.point_at(e.position);
            self.buffer.place(at, false);
            self.marked = None;
            self.moved(cx);
        }
        let state = wings_ui::field_menu::FieldMenuState {
            position: e.position,
            has_selection: self.buffer.has_selection(),
            has_text: self.buffer.len() > 0,
            masked: false,
        };
        let weak = cx.weak_entity();
        let alive = weak.clone();
        wings_ui::field_menu::open(
            state,
            self.focus.clone(),
            move |_| alive.upgrade().is_some(),
            move |cmd, _, cx| {
                use wings_ui::field_menu::FieldEditCommand as C;
                let _ = weak.update(cx, |editor, cx| match cmd {
                    C::Cut if !editor.locked && editor.buffer.has_selection() => {
                        editor.copy(true, cx)
                    }
                    C::Copy if editor.buffer.has_selection() => editor.copy(false, cx),
                    C::Paste if !editor.locked => editor.paste(cx),
                    C::SelectAll => editor.select_all(cx),
                    _ => {}
                });
            },
            window,
            cx,
        );
    }

    fn on_mouse_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(offset) = self.drag {
            if e.pressed_button == Some(MouseButton::Left) {
                self.drag_scroll(e.position.y, offset, cx);
            } else {
                self.drag = None;
            }
            return;
        }
        if !self.selecting {
            return;
        }
        if e.pressed_button == Some(MouseButton::Left) {
            let pos = self.point_at(e.position);
            self.buffer.place(pos, true);
            self.moved(cx);
        } else {
            self.selecting = false;
        }
    }

    fn on_wheel(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let mut by = e.delta.pixel_delta(px(LINE_PX));
        if e.modifiers.shift && by.x == px(0.0) {
            by = point(by.y, px(0.0));
        }
        self.scroll -= by;
        self.follow = false;
        cx.notify();
    }

    fn runs(&self, line: usize, display: &Display) -> Vec<TextRun> {
        let ink = self.theme.text_primary();
        let text = &display.text;
        let mut runs = Vec::new();
        let mut at = 0;
        for (range, style) in self.colors.get(line).into_iter().flatten() {
            let (from, to) = (display.index(range.start), display.index(range.end));
            if from < at || to <= from || to > text.len() {
                continue;
            }
            if from > at {
                runs.push(run(from - at, ink));
            }
            let mut part = run(to - from, style.color.unwrap_or(ink));
            part.font.style = style.font_style.unwrap_or_default();
            runs.push(part);
            at = to;
        }
        if at < text.len() || runs.is_empty() {
            runs.push(run(text.len() - at, ink));
        }
        runs
    }

    fn layout(&mut self, bounds: Bounds<Pixels>, wrap: bool, window: &Window) -> Frame {
        let rows = self.visible(bounds, wrap, window);
        let mut fills = Vec::new();
        let mut caret = None;
        let height = px(LINE_PX);
        let selection = self.buffer.selection();
        let focused = self.blinker.is_some();
        let tint = self.theme.code_selection();
        let pos = self.buffer.caret;
        let left = self.text_left();
        for row in &rows {
            let x = |col| left + row.x(col);
            let top = row.top;
            if self.buffer.has_selection()
                && selection.start <= row.end()
                && selection.end > row.start()
            {
                let from = x(row.start().max(selection.start).1);
                let mut to = x(row.end().min(selection.end).1);
                if row.final_part() && selection.end.0 > row.line {
                    to += px(4.);
                }
                if to > from {
                    fills.push((
                        Bounds::from_corners(point(from, top), point(to, top + height)),
                        tint,
                    ));
                }
            }
            if row.line == pos.0
                && let Some(marked) = &self.marked
            {
                let (from, to) = (x(marked.start), x(marked.end));
                if to > from {
                    let area = Bounds::from_corners(
                        point(from, top + height - px(2.)),
                        point(to, top + height - px(1.)),
                    );
                    fills.push((area, self.theme.text_primary()));
                }
            }
            if focused && self.blink && row.contains(pos, self.upstream) {
                let at = point(x(pos.1), top + px(2.));
                caret = Some(Bounds::new(at, size(px(CARET_PX), height - px(4.))));
            }
        }
        Frame { fills, rows, caret }
    }

    fn render_text(&self, wrap: bool, cx: &Context<Self>) -> AnyElement {
        let (entity, painted) = (cx.entity(), cx.entity());
        canvas(
            move |bounds, window, cx| entity.update(cx, |e, _| e.layout(bounds, wrap, window)),
            move |bounds, frame, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                paint(&painted, bounds, frame, window, cx);
                // Drags keep going outside the editor, so these listen to the whole window.
                let moved = painted.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase.bubble() {
                        moved.update(cx, |editor, cx| editor.on_mouse_move(e, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() {
                        painted.update(cx, |editor, _| {
                            editor.selecting = false;
                            editor.drag = None;
                        });
                    }
                });
            },
        )
        .size_full()
        .into_any_element()
    }
}

fn paint(
    editor: &gpui::Entity<CodeEditor>,
    bounds: Bounds<Pixels>,
    frame: Frame,
    window: &mut Window,
    cx: &mut App,
) {
    let (gutter, left, ink, thumb, thumb_color) = {
        let e = editor.read(cx);
        (
            e.gutter(),
            e.text_left(),
            e.theme.text_primary(),
            e.thumb,
            e.theme.scrollbar_thumb(),
        )
    };
    let height = px(LINE_PX);
    window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
        for row in &frame.rows {
            let Some(number) = row.number() else {
                continue;
            };
            let at = point(bounds.left() + gutter - px(8.) - number.width(), row.top);
            let _ = number.paint(at, height, TextAlign::Left, None, window, cx);
        }
        let mut text = bounds;
        text.origin.x += gutter;
        text.size.width -= gutter;
        window.with_content_mask(Some(gpui::ContentMask { bounds: text }), |window| {
            for (area, color) in frame.fills {
                window.paint_quad(fill(area, color));
            }
            for row in &frame.rows {
                let _ = row.shaped().paint(
                    point(left, row.top),
                    height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if let Some(caret) = frame.caret {
                window.paint_quad(fill(caret, ink));
            }
            if let Some(thumb) = thumb {
                window.paint_quad(fill(thumb, thumb_color).corner_radii(px(2.5)));
            }
        });
    });
    editor.update(cx, |editor, _| editor.rows = frame.rows);
}

impl Render for CodeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Inherit the pane's wrapping policy without remounting the editor or
        // using the presence of a syntax colorer as a proxy for language.
        let wrap = window.text_style().white_space == gpui::WhiteSpace::Normal;
        div()
            .id("code-editor")
            .debug_selector(|| "code-editor".to_owned())
            .size_full()
            .min_h_0()
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|e, _: &Undo, _, cx| e.edit(cx, |b| b.undo())))
            .on_action(cx.listener(|e, _: &Redo, _, cx| e.edit(cx, |b| b.redo())))
            .on_action(cx.listener(|e, _: &SelectAll, _, cx| e.select_all(cx)))
            .on_action(cx.listener(|e, _: &Copy, _, cx| e.copy(false, cx)))
            .on_action(cx.listener(|e, _: &Cut, _, cx| e.copy(true, cx)))
            .on_action(cx.listener(|e, _: &Paste, _, cx| e.paste(cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_context_mouse_down))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(self.render_text(wrap, cx))
    }
}
