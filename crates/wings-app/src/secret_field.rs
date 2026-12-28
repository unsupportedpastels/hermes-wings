//! One-line text field for the password, secret and vault prompts.
//!
//! The composer's input keeps undo states and emits its text in events, so it is not used
//! here. This field holds one [`SecretText`], which is wiped on every edit and on drop. A
//! masked field shapes bullets only, answers the input method with bullets, and refuses
//! copy and cut. The text is painted, never published as an accessibility label.

use std::ops::Range;
use wings_ui::scale::px;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Point, Render, ShapedLine,
    SharedString, Styled, TextAlign, TextRun, UTF16Selection, Window, canvas, div, fill, point,
    prelude::FluentBuilder, size,
};
use wings_composer::edit_menu::{Copy, Cut, Paste, SelectAll};
use wings_protocol::secret::SecretText;
use wings_tokens::generated::{font_size, radius};
use wings_ui::Theme;

const MASK: &str = "•";
const FIELD_HEIGHT: f32 = 36.0;
const FIELD_PAD_X: f32 = 12.0;
const LINE_HEIGHT: f32 = 20.0;
const CARET_WIDTH: f32 = 1.5;

/// The field's text changed. It does not say how.
pub(crate) struct SecretFieldEdited;

pub(crate) struct SecretField {
    focus: FocusHandle,
    text: SecretText,
    /// Byte offsets into `text`, always on a character boundary.
    caret: usize,
    anchor: usize,
    marked: Option<Range<usize>>,
    masked: bool,
    name: &'static str,
    placeholder: SharedString,
    line: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    scroll: Pixels,
}

impl EventEmitter<SecretFieldEdited> for SecretField {}

impl Focusable for SecretField {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SecretField {
    pub(crate) fn new(
        name: &'static str,
        placeholder: impl Into<SharedString>,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: wings_ui::text_focus::mark(cx.focus_handle(), cx),
            text: SecretText::default(),
            caret: 0,
            anchor: 0,
            marked: None,
            masked,
            name,
            placeholder: placeholder.into(),
            line: None,
            bounds: None,
            scroll: px(0.0),
        }
    }

    pub(crate) fn text(&self) -> &SecretText {
        &self.text
    }

    pub(crate) fn text_mut(&mut self) -> &mut SecretText {
        &mut self.text
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.text.clear();
        (self.caret, self.anchor, self.marked) = (0, 0, None);
        self.edited(cx);
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        self.line = None;
        cx.emit(SecretFieldEdited);
        cx.notify();
    }

    fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        // A native one-line field drops line breaks from pasted text.
        let lines = SecretText::from(text.split(['\n', '\r']).collect::<String>());
        self.text.splice(range.clone(), lines.expose());
        self.caret = range.start + lines.expose().len();
        (self.anchor, self.marked) = (self.caret, None);
        self.edited(cx);
    }

    fn before(&self, at: usize) -> usize {
        self.text.expose()[..at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn after(&self, at: usize) -> usize {
        self.text.expose()[at..]
            .chars()
            .next()
            .map_or(at, |c| at + c.len_utf8())
    }

    fn move_to(&mut self, at: usize, select: bool, cx: &mut Context<Self>) {
        self.caret = at;
        if !select {
            self.anchor = at;
        }
        cx.notify();
    }

    fn mask_offset(&self, at: usize) -> usize {
        if self.masked {
            self.text.expose()[..at].chars().count() * MASK.len()
        } else {
            at
        }
    }

    fn unmask(&self, at: usize) -> usize {
        if !self.masked {
            return at.min(self.text.expose().len());
        }
        self.text
            .expose()
            .char_indices()
            .nth(at / MASK.len())
            .map_or(self.text.expose().len(), |(i, _)| i)
    }

    fn at_utf16(&self, units: usize) -> usize {
        let mut seen = 0;
        for (at, c) in self.text.expose().char_indices() {
            if seen >= units {
                return at;
            }
            seen += c.len_utf16();
        }
        self.text.expose().len()
    }

    fn to_utf16(&self, at: usize) -> usize {
        self.text.expose()[..at].chars().map(char::len_utf16).sum()
    }

    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|r| self.at_utf16(r.start)..self.at_utf16(r.end.max(r.start)))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        (self.anchor, self.caret) = (0, self.text.expose().len());
        cx.notify();
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let sel = self.selection();
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = SecretText::from(text);
            self.replace(sel, text.expose(), cx);
        }
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let sel = self.selection();
        if !self.masked && !sel.is_empty() {
            let copied = self.text.expose()[sel.clone()].to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(copied));
            if cut {
                self.replace(sel, "", cx);
            }
        }
    }

    fn delete_range(&mut self, fallback: Range<usize>, cx: &mut Context<Self>) {
        let sel = self.selection();
        let range = if sel.is_empty() { fallback } else { sel };
        if !range.is_empty() {
            self.replace(range, "", cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.on_key_down_for(event, cfg!(target_os = "macos"), cx);
    }

    pub(crate) fn on_key_down_for(
        &mut self,
        event: &KeyDownEvent,
        mac: bool,
        cx: &mut Context<Self>,
    ) {
        // The IME still owns the candidate. In particular, do not bubble
        // Enter or Escape to the prompt or move its focus on Tab.
        if self.marked.is_some() {
            cx.stop_propagation();
            return;
        }
        let m = event.keystroke.modifiers;
        let (command, word) = if mac {
            (m.platform && !m.control, m.alt)
        } else {
            (m.control && !m.platform && !m.alt, m.control)
        };
        let mac_ctrl = mac && m.control && !m.platform && !m.alt && !m.function;
        let end = self.text.expose().len();
        let sel = self.selection();
        match event.keystroke.key.as_str() {
            "backspace" | "delete" => {
                let back = event.keystroke.key == "backspace";
                // Word steps would show where a hidden password has spaces: take it all.
                let fallback = match (back, word || command) {
                    (true, true) => 0..self.caret,
                    (true, false) => self.before(self.caret)..self.caret,
                    (false, true) => self.caret..end,
                    (false, false) => self.caret..self.after(self.caret),
                };
                self.delete_range(fallback, cx);
            }
            "left" if command || word => self.move_to(0, m.shift, cx),
            "right" if command || word => self.move_to(end, m.shift, cx),
            "left" if !sel.is_empty() && !m.shift => self.move_to(sel.start, false, cx),
            "right" if !sel.is_empty() && !m.shift => self.move_to(sel.end, false, cx),
            "left" => self.move_to(self.before(self.caret), m.shift, cx),
            "right" => self.move_to(self.after(self.caret), m.shift, cx),
            "home" | "up" => self.move_to(0, m.shift, cx),
            "end" | "down" => self.move_to(end, m.shift, cx),
            "a" if command => self.select_all(cx),
            "v" if command => self.paste(cx),
            key @ ("c" | "x") if command => self.copy(key == "x", cx),
            "a" if mac_ctrl => self.move_to(0, m.shift, cx),
            "e" if mac_ctrl => self.move_to(end, m.shift, cx),
            "b" if mac_ctrl => self.move_to(self.before(self.caret), m.shift, cx),
            "f" if mac_ctrl => self.move_to(self.after(self.caret), m.shift, cx),
            "d" if mac_ctrl => self.delete_range(self.caret..self.after(self.caret), cx),
            "h" if mac_ctrl => self.delete_range(self.before(self.caret)..self.caret, cx),
            // Kill keys delete without ever touching the clipboard or kill buffer.
            "k" if mac_ctrl => self.delete_range(self.caret..end, cx),
            "u" | "w" if mac_ctrl => self.delete_range(0..self.caret, cx),
            // Do not yank into a secret field.
            "y" if mac_ctrl => {}
            // Typed characters arrive through the input handler below.
            _ => return,
        }
        cx.stop_propagation();
    }

    fn offset_at(&self, position: Point<Pixels>) -> Option<usize> {
        let (line, bounds) = (self.line.as_ref()?, self.bounds?);
        let shown = line.closest_index_for_x(position.x - bounds.left() + self.scroll);
        Some(self.unmask(shown))
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let focus = self.focus.clone();
        w.focus(&focus, cx);
        if ev.click_count > 1 {
            (self.anchor, self.caret) = (0, self.text.expose().len());
            cx.notify();
        } else {
            let at = self.offset_at(ev.position).unwrap_or(self.caret);
            self.move_to(at, ev.modifiers.shift, cx);
        }
    }

    fn on_context_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let focus = self.focus.clone();
        window.focus(&focus, cx);
        if self.selection().is_empty()
            && let Some(at) = self.offset_at(ev.position)
        {
            self.move_to(at, false, cx);
        }
        let state = wings_ui::field_menu::FieldMenuState {
            position: ev.position,
            has_selection: !self.selection().is_empty(),
            has_text: !self.text.is_empty(),
            masked: self.masked,
        };
        let weak = cx.weak_entity();
        let alive = weak.clone();
        wings_ui::field_menu::open(
            state,
            focus,
            move |_| alive.upgrade().is_some(),
            move |cmd, _, cx| {
                use wings_ui::field_menu::FieldEditCommand as C;
                let _ = weak.update(cx, |field, cx| match cmd {
                    C::Cut => field.copy(true, cx),
                    C::Copy => field.copy(false, cx),
                    C::Paste => field.paste(cx),
                    C::SelectAll => field.select_all(cx),
                });
            },
            window,
            cx,
        );
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if ev.pressed_button == Some(MouseButton::Left)
            && let Some(at) = self.offset_at(ev.position)
            && at != self.caret
        {
            self.move_to(at, true, cx);
        }
    }

    fn shape(&mut self, theme: &Theme, bounds: Bounds<Pixels>, window: &mut Window) {
        let empty = self.text.is_empty();
        let shown: SharedString = if empty {
            self.placeholder.clone()
        } else if self.masked {
            MASK.repeat(self.text.expose().chars().count()).into()
        } else {
            self.text.expose().to_owned().into()
        };
        let font = window.text_style().font();
        let base_color = if empty {
            theme.text_quaternary()
        } else {
            theme.text_primary()
        };
        let make_run = |len, color| TextRun {
            len,
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let sel = self.selection();
        let mut runs = Vec::with_capacity(3);
        if !empty && self.focus.is_focused(window) && !sel.is_empty() {
            let (_, sel_fg) = theme.input_selection();
            let (ds, de) = (self.mask_offset(sel.start), self.mask_offset(sel.end));
            if ds > 0 {
                runs.push(make_run(ds, base_color));
            }
            runs.push(make_run(de - ds, sel_fg));
            if de < shown.len() {
                runs.push(make_run(shown.len() - de, base_color));
            }
        } else {
            runs.push(make_run(shown.len(), base_color));
        }
        let line = window.text_system().shape_line(
            shown,
            px(font_size::PORTAL_TYPE_BODY_SIZE),
            &runs,
            None,
        );
        // Keep the caret in view.
        let caret = if empty {
            px(0.0)
        } else {
            line.x_for_index(self.mask_offset(self.caret))
        };
        let room = (bounds.size.width - px(CARET_WIDTH)).max(px(0.0));
        self.scroll = self.scroll.min(caret).max(caret - room).max(px(0.0));
        (self.line, self.bounds) = (Some(line), Some(bounds));
    }

    fn paint(&self, theme: &Theme, window: &mut Window, cx: &mut App) {
        let (Some(line), Some(bounds)) = (self.line.as_ref(), self.bounds) else {
            return;
        };
        let focused = self.focus.is_focused(window);
        let x = |at: usize| {
            let shown = if self.text.is_empty() {
                0
            } else {
                self.mask_offset(at)
            };
            bounds.left() + line.x_for_index(shown) - self.scroll
        };
        let sel = self.selection();
        if focused && !sel.is_empty() {
            let (sel_bg, _) = theme.input_selection();
            let area = Bounds::from_corners(
                point(x(sel.start), bounds.top()),
                point(x(sel.end), bounds.bottom()),
            );
            window.paint_quad(fill(area, sel_bg));
        }
        let origin = point(bounds.left() - self.scroll, bounds.top());
        let _ = line.paint(
            origin,
            bounds.size.height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
        if focused && sel.is_empty() {
            let caret = Bounds::new(
                point(x(self.caret), bounds.top() + px(2.0)),
                size(px(CARET_WIDTH), bounds.size.height - px(4.0)),
            );
            window.paint_quad(fill(caret, theme.text_primary()));
        }
    }
}

impl EntityInputHandler for SecretField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.target(Some(range));
        *adjusted = Some(self.to_utf16(bytes.start)..self.to_utf16(bytes.end));
        let text = &self.text.expose()[bytes];
        Some(if self.masked {
            MASK.repeat(text.encode_utf16().count())
        } else {
            text.to_owned()
        })
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let sel = self.selection();
        Some(UTF16Selection {
            range: self.to_utf16(sel.start)..self.to_utf16(sel.end),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let mark = self.marked.clone()?;
        Some(self.to_utf16(mark.start)..self.to_utf16(mark.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(self.target(range), text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.target(range);
        self.replace(target.clone(), text, cx);
        self.marked = (self.caret > target.start).then_some(target.start..self.caret);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.line.as_ref()?;
        let bytes = self.target(Some(range));
        let x = |at| element.left() + line.x_for_index(self.mask_offset(at)) - self.scroll;
        Some(Bounds::from_corners(
            point(x(bytes.start), element.top()),
            point(x(bytes.end), element.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.bounds.filter(|b| b.contains(&position))?;
        Some(self.to_utf16(self.offset_at(position)?))
    }
}

impl Render for SecretField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx);
        let (measured, painted) = (cx.entity(), cx.entity());
        let name = self.name;
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .w_full()
            .h(px(FIELD_HEIGHT))
            .px(px(FIELD_PAD_X))
            .flex()
            .items_center()
            .overflow_hidden()
            .rounded(px(radius::PORTAL_RADIUS_CONTROL))
            .border_1()
            .border_color(theme.border_field())
            .when(self.focus.is_focused(window), |el| {
                el.border_color(theme.text_brand())
            })
            .bg(theme.field())
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|f, _: &SelectAll, _, cx| f.select_all(cx)))
            .on_action(cx.listener(|f, _: &Copy, _, cx| f.copy(false, cx)))
            .on_action(cx.listener(|f, _: &Cut, _, cx| f.copy(true, cx)))
            .on_action(cx.listener(|f, _: &Paste, _, cx| f.paste(cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_context_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        measured.update(cx, |field, _| field.shape(&theme, bounds, window));
                    },
                    move |bounds, (), window, cx| {
                        let focus = painted.read(cx).focus.clone();
                        let handler = ElementInputHandler::new(bounds, painted.clone());
                        window.handle_input(&focus, handler, cx);
                        painted.update(cx, |field, cx| field.paint(&theme, window, cx));
                    },
                )
                .w_full()
                .h(px(LINE_HEIGHT)),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Keystroke, TestAppContext, VisualTestContext};

    use super::*;

    fn open_field(
        cx: &mut TestAppContext,
        masked: bool,
        initial: &str,
    ) -> (gpui::Entity<SecretField>, VisualTestContext) {
        let win = cx.add_window(|_, cx| {
            let mut f = SecretField::new("secret-test", "Enter", masked, cx);
            f.text = SecretText::from(initial.to_owned());
            (f.anchor, f.caret) = (initial.len(), initial.len());
            f
        });
        let field = win.entity(cx).unwrap();
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        vcx.update(|w, cx| {
            w.activate_window();
            let focus = field.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
        });
        vcx.run_until_parked();
        (field, vcx)
    }

    fn send_key(
        field: &gpui::Entity<SecretField>,
        vcx: &mut VisualTestContext,
        spec: &'static str,
        mac: bool,
    ) {
        let ev = KeyDownEvent {
            keystroke: Keystroke::parse(spec).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        vcx.update(|_, cx| field.update(cx, |f, cx| f.on_key_down_for(&ev, mac, cx)));
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn masked_secret_field_never_copies_to_clipboard_or_kill_buffer(cx: &mut TestAppContext) {
        let (field, mut vcx) = open_field(cx, true, "top-secret-pw");
        vcx.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("SENTINEL".into()));
        });
        vcx.dispatch_action(SelectAll);
        vcx.dispatch_action(Copy);
        vcx.dispatch_action(Cut);
        send_key(&field, &mut vcx, "ctrl-c", false);
        send_key(&field, &mut vcx, "ctrl-x", false);
        let clip = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(clip.as_deref(), Some("SENTINEL"));
        let val = vcx.update(|_, cx| field.read(cx).text().expose().to_owned());
        assert_eq!(val, "top-secret-pw");

        // macOS Ctrl navigation and kill keys work without leaking or yanking.
        send_key(&field, &mut vcx, "ctrl-a", true);
        send_key(&field, &mut vcx, "ctrl-f", true);
        send_key(&field, &mut vcx, "ctrl-d", true);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            "tp-secret-pw"
        );
        send_key(&field, &mut vcx, "ctrl-h", true);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            "p-secret-pw"
        );
        send_key(&field, &mut vcx, "ctrl-f", true);
        send_key(&field, &mut vcx, "ctrl-k", true);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            "p"
        );
        send_key(&field, &mut vcx, "ctrl-w", true);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            ""
        );
        // Ctrl+Y does not yank killed secret back into the field.
        send_key(&field, &mut vcx, "ctrl-y", true);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            ""
        );
        let clip_after = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(clip_after.as_deref(), Some("SENTINEL"));

        // Paste action still works.
        vcx.dispatch_action(Paste);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            "SENTINEL"
        );
    }

    #[gpui::test]
    fn unmasked_secret_field_supports_select_all_and_clipboard_actions(cx: &mut TestAppContext) {
        let (field, mut vcx) = open_field(cx, false, "alice@example.test");
        vcx.dispatch_action(SelectAll);
        vcx.dispatch_action(Copy);
        let clip = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(clip.as_deref(), Some("alice@example.test"));
        vcx.dispatch_action(Cut);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            ""
        );
        vcx.dispatch_action(Paste);
        assert_eq!(
            vcx.update(|_, cx| field.read(cx).text().expose().to_owned()),
            "alice@example.test"
        );
    }
}
