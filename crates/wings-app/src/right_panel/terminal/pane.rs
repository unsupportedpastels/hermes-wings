//! One terminal: its screen, its shell, and everything the user does to it.

use std::{ops::Range, time::Duration};

use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EventEmitter,
    FocusHandle, Font, InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ScrollEvent, Size, Styled, Subscription, Task, Window, canvas, div, prelude::FluentBuilder,
    size,
};
use wings_i18n::generated::strings as s;
use wings_protocol::core::chat::agent_output::Unread;
use wings_ui::controls::{ButtonSize, ButtonVariant, button};
use wings_ui::{Theme, icon::spinner, scale::px};

use super::face;
use super::history;
use super::keys::{self, MouseKind};
use super::paint::{self, Palette};
use super::screen::MouseMode;
use super::session::{End, Event, Launch, Link, ShellId};
use super::text::{self, Place, Selection, Unit, columns, extend, link_at, unit_at};
use super::vt::Terminal;

const BLINK: Duration = Duration::from_millis(600);
/// Most output applied before the window gets to paint.
const BATCH_BYTES: usize = 256 * 1024;
const BATCH_PAUSE: Duration = Duration::from_millis(4);
const INSET: f32 = 8.0;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PaneEvent {
    /// The shell finished; the tab goes away.
    Exited,
    OpenLink {
        url: String,
        external: bool,
    },
    AddToChat(String),
    Menu(Point<Pixels>),
    /// Something that is remembered between runs may have changed.
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Starting,
    Open,
    Reconnecting,
    /// Not connected. `retry` means Enter starts it again.
    Closed {
        retry: bool,
    },
    /// Shows output only; there is no shell to type into.
    ReadOnly,
}

pub(crate) struct Pane {
    pub(super) title: String,
    /// Where its shell runs; `None` for a read-only view.
    pub(super) launch: Option<Launch>,
    /// The shell's folder as last reported.
    pub(super) cwd: String,
    /// Text of an earlier run shown above the shell.
    restored: String,
    /// Text to remember for the next run.
    history: String,
    /// The user has typed since the app started.
    typed: bool,
    pub(super) status: Status,
    pub(super) vt: Terminal,
    pub(super) palette: Palette,
    pub(super) font: Font,
    /// The setting `font` was found for; `None` before the first frame.
    pub(super) font_setting: Option<String>,
    pub(super) cell: Size<Pixels>,
    pub(super) focus: FocusHandle,
    theme: Theme,
    link: Option<Link>,
    #[cfg(test)]
    recorded_input: Vec<Vec<u8>>,
    resuming: bool,
    pub(super) bounds: Bounds<Pixels>,
    /// First line shown while scrolled back; `None` follows the output.
    top: Option<usize>,
    wheel: f32,
    pub(super) selection: Option<Selection>,
    selecting: bool,
    /// Button a program was told is down.
    held: Option<u8>,
    last_cell: Option<(usize, usize)>,
    hover: Option<text::Found>,
    pub(super) composing: String,
    focused: bool,
    blink: bool,
    blinker: Option<Task<()>>,
    reader: Option<Task<()>>,
    /// Size the shell was last told.
    last_size: (usize, usize),
    _watch: [Subscription; 3],
}

impl EventEmitter<PaneEvent> for Pane {}

#[cfg(test)]
#[path = "switch_tests.rs"]
mod switch_tests;

impl Pane {
    /// Shows `launch`'s shell under `restored`, or nothing but output without a `launch`.
    pub(super) fn new(
        launch: Option<Launch>,
        restored: String,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = wings_ui::text_focus::mark(cx.focus_handle(), cx);
        let watch = [
            cx.on_focus(&focus, window, |pane, _, cx| pane.set_focused(true, cx)),
            cx.on_blur(&focus, window, |pane, _, cx| pane.set_focused(false, cx)),
            face::watch(cx),
        ];
        let mut pane = Self {
            title: s::RIGHT_SIDEBAR_TERMINAL.to_owned(),
            status: if launch.is_some() {
                Status::Starting
            } else {
                Status::ReadOnly
            },
            cwd: launch.as_ref().map_or_else(String::new, |l| l.cwd.clone()),
            launch,
            history: restored.clone(),
            restored,
            typed: false,
            vt: Terminal::new(80, 24),
            palette: Palette::new(theme),
            font: face::resolve("", Vec::new),
            font_setting: None,
            cell: size(px(1.0), px(1.0)),
            focus,
            theme,
            link: None,
            #[cfg(test)]
            recorded_input: Vec::new(),
            resuming: false,
            bounds: Bounds::default(),
            top: None,
            wheel: 0.0,
            selection: None,
            selecting: false,
            held: None,
            last_cell: None,
            hover: None,
            composing: String::new(),
            focused: false,
            blink: true,
            blinker: None,
            reader: None,
            last_size: (80, 24),
            _watch: watch,
        };
        pane.vt.colors = pane.palette.reported();
        pane.feed_restored();
        pane
    }

    fn feed_restored(&mut self) {
        if !self.restored.is_empty() {
            self.vt.feed(self.restored.as_bytes());
            self.vt.feed(b"\x1b[0m\r\n");
            // Old text asks nothing of the new shell.
            self.vt.take_replies();
        }
    }

    /// The recent text to remember. A terminal nobody typed into keeps what it was restored
    /// with, so that reopening it over and over does not pile up prompts.
    pub(super) fn history(&mut self) -> &str {
        if self.typed && !self.vt.screen.is_alternate() {
            self.history = history::save(&self.vt.screen);
        }
        &self.history
    }

    /// Adds output to a read-only view.
    pub(super) fn show(&mut self, unread: &Unread, cx: &mut Context<Self>) {
        if unread.restart {
            self.vt.screen.reset();
            (self.selection, self.top, self.hover) = (None, None, None);
        }
        // Pipes end lines with a line feed alone.
        let text = unread.text.replace("\r\n", "\n").replace('\n', "\r\n");
        self.vt.feed(text.as_bytes());
        self.vt.take_replies();
        cx.notify();
    }

    pub(super) fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        let palette = Palette::new(theme);
        self.theme = theme;
        if palette.reported() != self.vt.colors || palette.surface != self.palette.surface {
            self.vt.colors = palette.reported();
            self.palette = palette;
            cx.notify();
        }
    }

    fn start(&mut self, resume: Option<ShellId>, cx: &mut Context<Self>) {
        let Some(mut launch) = self.launch.clone() else {
            return;
        };
        launch.cwd.clone_from(&self.cwd);
        self.resuming = resume.is_some();
        self.status = Status::Starting;
        let link = Link::open(launch, self.vt.screen.size(), resume);
        let events = link.events.clone();
        self.link = Some(link);
        self.reader = Some(cx.spawn(async move |weak, cx| {
            while let Ok(first) = events.recv().await {
                let (mut batch, mut bytes) = (vec![first], 0);
                while bytes < BATCH_BYTES
                    && let Ok(event) = events.try_recv()
                {
                    if let Event::Output { bytes: more, .. } = &event {
                        bytes += more.len();
                    }
                    batch.push(event);
                }
                let applied = weak.update(cx, |pane, cx| {
                    batch.into_iter().for_each(|event| pane.apply(event, cx));
                    cx.emit(PaneEvent::Changed);
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
                cx.background_executor().timer(BATCH_PAUSE).await;
            }
        }));
        cx.notify();
    }

    fn apply(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Open {
                shell,
                cwd,
                resumed,
            } => {
                self.title = shell;
                self.cwd = cwd;
                (self.status, self.resuming) = (Status::Open, false);
                #[cfg(windows)]
                if self.launch.as_ref().is_some_and(super::local::is_for) {
                    self.vt.screen.shelve();
                }
                if resumed {
                    // The gateway sends the whole history again.
                    self.vt.screen.reset();
                    (self.selection, self.top, self.hover) = (None, None, None);
                    self.feed_restored();
                }
            }
            Event::Output { bytes, replay } => {
                self.vt.feed(&bytes);
                let replies = self.vt.take_replies();
                if let Some(link) = self
                    .link
                    .as_ref()
                    .filter(|_| !replay && !replies.is_empty())
                {
                    link.send(replies);
                }
                if let Some(cwd) = &self.vt.cwd {
                    self.cwd.clone_from(cwd);
                }
                if self.vt.screen.is_alternate() {
                    self.top = None;
                }
            }
            Event::Reconnecting => self.status = Status::Reconnecting,
            Event::End(End::Exited) => cx.emit(PaneEvent::Exited),
            // The old shell is gone, so the request to return to it opens a new one.
            Event::End(End::Expired) if self.resuming => self.start(None, cx),
            Event::End(end) => {
                let retry = end != End::Unsupported;
                self.status = Status::Closed { retry };
                let text = if retry {
                    s::RIGHT_SIDEBAR_TERMINAL_DISCONNECTED_BODY
                } else {
                    s::RIGHT_SIDEBAR_TERMINAL_GATEWAY_TOO_OLD_BODY
                };
                self.vt.screen.soft_reset();
                self.vt
                    .feed(format!("\x1b[?1049l\r\n{text}\r\n").as_bytes());
                self.top = None;
            }
        }
    }

    /// Sends the user's input to the shell, returning to the newest output.
    pub(super) fn input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.status == Status::ReadOnly {
            return;
        }
        (self.top, self.blink) = (None, true);
        cx.notify();
        match self.status {
            Status::Closed { retry: true } if bytes == b"\r" => {
                let shell = self.link.as_ref().and_then(Link::detach);
                self.start(shell, cx);
            }
            Status::Open => {
                self.typed = true;
                #[cfg(test)]
                if self.link.is_none() {
                    self.recorded_input.push(bytes.clone());
                }
                if let Some(link) = &self.link {
                    link.send(bytes);
                }
            }
            _ => {}
        }
    }

    pub(super) fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let bytes = keys::paste(text, self.vt.screen.modes.bracketed_paste);
        if !bytes.is_empty() {
            self.input(bytes, cx);
        }
    }

    pub(super) fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.paste_text(&text, cx);
        }
    }

    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let text = self.selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.clear_selection(cx);
        }
    }

    pub(super) fn selected_text(&self) -> String {
        let range = self.selection.filter(|q| q.from != q.to);
        range.map_or_else(String::new, |q| self.vt.screen.text(q.from, q.to))
    }
    pub(super) fn has_selection(&self) -> bool {
        self.selection.is_some_and(|q| q.from != q.to)
    }
    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selection = None;
        cx.notify();
    }
    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        let (cols, rows) = self.vt.screen.size();
        let from = (self.vt.screen.first_line(), 0);
        let to = (self.vt.screen.screen_line() + rows - 1, cols);
        self.selection = Some(Selection {
            anchor: (from, from),
            from,
            to,
            unit: Unit::Character,
        });
        cx.notify();
    }
    pub(super) fn add_selection_to_chat(&mut self, cx: &mut Context<Self>) {
        let text = self.selected_text();
        if !text.trim().is_empty() {
            cx.emit(PaneEvent::AddToChat(text));
            self.clear_selection(cx);
        }
    }

    fn set_focused(&mut self, focused: bool, cx: &mut Context<Self>) {
        (self.focused, self.blink) = (focused, true);
        if self.vt.screen.modes.focus_events
            && let Some(link) = &self.link
        {
            link.send(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec());
        }
        self.blinker = focused.then(|| {
            cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    let alive = weak.update(cx, |pane, cx| {
                        pane.blink = !pane.blink;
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

    pub(super) fn top_line(&self) -> usize {
        let bottom = self.vt.screen.screen_line();
        let top = self.top.unwrap_or(bottom);
        top.clamp(self.vt.screen.first_line(), bottom)
    }
    /// Where the cursor is drawn, and whether it is solid.
    pub(super) fn cursor_cell(&self) -> Option<(usize, usize, bool)> {
        let shown = self.vt.screen.modes.cursor_visible
            && self.status == Status::Open
            && self.top.is_none()
            && (self.blink || !self.focused);
        let (x, y) = self.vt.screen.cursor();
        shown.then_some((x, y, self.focused))
    }
    pub(super) fn cursor_width(&self) -> usize {
        let (x, y) = self.vt.screen.cursor();
        let row = self.vt.screen.line(self.vt.screen.screen_line() + y);
        let wide = row
            .and_then(|r| r.cells.get(x))
            .is_some_and(|c| c.width == 2);
        1 + usize::from(wide)
    }
    pub(super) fn composing(&self) -> Option<(usize, usize, &str)> {
        let (x, y) = self.vt.screen.cursor();
        (!self.composing.is_empty()).then_some((x, y, self.composing.as_str()))
    }
    pub(super) fn selected_columns(&self, line: usize, cols: usize) -> Option<Range<usize>> {
        let q = self.selection.filter(|q| q.from != q.to)?;
        columns(line, q.from, q.to, cols)
    }
    pub(super) fn hovered_columns(&self, line: usize) -> Option<Range<usize>> {
        let (from, to, _) = self.hover.as_ref()?;
        columns(line, *from, *to, usize::MAX)
    }

    /// Fits the grid to the space it was given.
    fn fit(&mut self, bounds: Bounds<Pixels>, cell: Size<Pixels>, cx: &mut Context<Self>) {
        (self.bounds, self.cell) = (bounds, cell);
        let count = |room: Pixels, each: Pixels| (room / each).floor().max(1.0) as usize;
        let cols = count(bounds.size.width, cell.width);
        let rows = count(bounds.size.height, cell.height);
        self.vt.screen.resize(cols, rows);
        let size = self.vt.screen.size();
        if self.link.is_none() && matches!(self.status, Status::Starting) {
            // The shell starts at the right size, so its first prompt is not drawn twice.
            self.last_size = size;
            return self.start(None, cx);
        }
        if self.last_size != size {
            (self.last_size, self.selection, self.hover) = (size, None, None);
            if let Some(link) = &self.link {
                link.resize(size.0, size.1);
            }
        }
    }

    fn cell_at(&self, at: Point<Pixels>) -> (usize, usize) {
        let (cols, rows) = self.vt.screen.size();
        let place = |v: Pixels, each: Pixels, max: usize| ((v / each).max(0.0) as usize).min(max);
        (
            place(at.x - self.bounds.left(), self.cell.width, cols - 1),
            place(at.y - self.bounds.top(), self.cell.height, rows - 1),
        )
    }
    /// The boundary between characters nearest to `at`, for selecting.
    fn place_at(&self, at: Point<Pixels>) -> Place {
        let (x, y) = self.cell_at(at);
        let within = (at.x - self.bounds.left()) / self.cell.width - x as f32;
        (self.top_line() + y, x + usize::from(within > 0.5))
    }

    /// Whether a program wants the mouse; a modifier hands it back to the user.
    fn reports_mouse(&self, m: Modifiers) -> bool {
        let forced = if cfg!(target_os = "macos") {
            m.alt
        } else {
            m.shift
        };
        self.vt.screen.modes.mouse != MouseMode::Off && !forced && self.status == Status::Open
    }
    fn report(&mut self, kind: MouseKind, button: u8, at: Point<Pixels>, m: Modifiers) -> bool {
        let cell = self.cell_at(at);
        if kind == MouseKind::Move && self.last_cell == Some(cell) {
            return true;
        }
        self.last_cell = Some(cell);
        let bytes = keys::mouse(kind, button, cell, m, self.vt.screen.modes);
        if let (Some(bytes), Some(link)) = (bytes, &self.link) {
            link.send(bytes);
        }
        true
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        let button = match e.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => return cx.emit(PaneEvent::Menu(e.position)),
            _ => return,
        };
        if self.link_modifier(e.modifiers)
            && button == 0
            && let Some((_, _, url)) = self.link_under(self.cell_at(e.position))
        {
            let external = e.modifiers.shift;
            return cx.emit(PaneEvent::OpenLink { url, external });
        }
        if self.reports_mouse(e.modifiers) {
            self.held = Some(button);
            self.report(MouseKind::Press, button, e.position, e.modifiers);
            return;
        }
        if button != 0 {
            return;
        }
        let place = self.place_at(e.position);
        if e.modifiers.shift
            && let Some(q) = self.selection
        {
            self.selecting = true;
            self.selection = Some(extend(&self.vt.screen, q, place));
            return cx.notify();
        }
        let unit = match e.click_count {
            0 | 1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let (x, y) = self.cell_at(e.position);
        let anchor = match unit {
            Unit::Character => (place, place),
            _ => unit_at(&self.vt.screen, (self.top_line() + y, x), unit),
        };
        self.selecting = true;
        self.selection = Some(Selection {
            anchor,
            from: anchor.0,
            to: anchor.1,
            unit,
        });
        cx.notify();
    }

    fn link_modifier(&self, m: Modifiers) -> bool {
        if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        }
    }

    fn on_mouse_move(&mut self, e: &MouseMoveEvent, inside: bool, cx: &mut Context<Self>) {
        if let Some(button) = self.held {
            self.report(MouseKind::Move, button, e.position, e.modifiers);
        } else if self.selecting {
            // Dragging past an edge scrolls toward it.
            if e.position.y < self.bounds.top() {
                self.scroll(-1, cx);
            } else if e.position.y > self.bounds.bottom() {
                self.scroll(1, cx);
            }
            let place = self.place_at(e.position);
            if let Some(q) = self.selection {
                self.selection = Some(extend(&self.vt.screen, q, place));
                cx.notify();
            }
        } else if inside {
            if self.reports_mouse(e.modifiers) {
                self.report(MouseKind::Move, 3, e.position, e.modifiers);
            }
            let hover = self.link_under(self.cell_at(e.position));
            if hover != self.hover {
                self.hover = hover;
                cx.notify();
            }
        } else if self.hover.take().is_some() {
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, e: &MouseUpEvent, cx: &mut Context<Self>) {
        if let Some(button) = self.held.take() {
            self.report(MouseKind::Release, button, e.position, e.modifiers);
        }
        if std::mem::take(&mut self.selecting) {
            cx.notify();
        }
    }

    fn on_wheel(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.wheel -= e.delta.pixel_delta(self.cell.height).y / self.cell.height;
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        let (up, count) = (lines < 0.0, lines.abs().min(100.0) as usize);
        if count == 0 {
            return;
        }
        if self.reports_mouse(e.modifiers) {
            for _ in 0..count {
                let button = if up { 64 } else { 65 };
                self.report(MouseKind::Press, button, e.position, e.modifiers);
            }
        } else if self.vt.screen.is_alternate() {
            // Full-screen programs without mouse support scroll with the arrow keys.
            let key: &[u8] = match (up, self.vt.screen.modes.app_cursor) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            if let Some(link) = self.link.as_ref().filter(|_| self.status == Status::Open) {
                link.send(key.repeat(count));
            }
        } else {
            let step = if up {
                -(count as isize)
            } else {
                count as isize
            };
            self.scroll(step, cx);
        }
    }

    pub(super) fn scroll(&mut self, lines: isize, cx: &mut Context<Self>) {
        if self.vt.screen.is_alternate() {
            return;
        }
        let (first, bottom) = (self.vt.screen.first_line(), self.vt.screen.screen_line());
        let top = self
            .top_line()
            .saturating_add_signed(lines)
            .clamp(first, bottom);
        self.top = (top < bottom).then_some(top);
        cx.notify();
    }

    /// The web address shown at a cell of the grid.
    pub(super) fn link_under(&self, (x, y): (usize, usize)) -> Option<text::Found> {
        link_at(&self.vt.screen, (self.top_line() + y, x))
    }

    fn on_key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        keys::handle_pane_key(self, e, cfg!(target_os = "macos"), cx);
    }

    fn render_screen(&self, cx: &Context<Self>) -> AnyElement {
        let (entity, painted) = (cx.entity(), cx.entity());
        canvas(
            move |bounds, window, cx| {
                entity.update(cx, |pane, cx| {
                    pane.follow_font(window, cx);
                    let cell = paint::cell_size(&pane.font, window);
                    pane.fit(bounds, cell, cx);
                });
                paint::layout(entity.read(cx), bounds, window)
            },
            move |bounds, frame, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    paint::paint(frame, window, cx);
                });
                // Drags keep going outside the terminal, so these listen to the whole window.
                let moved = painted.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase.bubble() {
                        let inside = bounds.contains(&e.position);
                        moved.update(cx, |pane, cx| pane.on_mouse_move(e, inside, cx));
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() {
                        painted.update(cx, |pane, cx| pane.on_mouse_up(e, cx));
                    }
                });
            },
        )
        .size_full()
        .into_any_element()
    }

    /// The button beside a finished selection.
    fn render_add_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let q = self
            .selection
            .filter(|q| q.from != q.to && !self.selecting)?;
        if self.selected_text().trim().is_empty() {
            return None;
        }
        let row = (q.to.0 + 1).saturating_sub(self.top_line()) as f32;
        let room = self.bounds.size;
        let top = (self.cell.height * row + px(4.0)).min(room.height - px(26.0));
        let left = (self.cell.width * q.to.1 as f32 - px(128.0)).max(px(0.0));
        let key = if cfg!(target_os = "macos") {
            "⌘L"
        } else {
            "Ctrl+L"
        };
        let label = format!("{}  {key}", s::RIGHT_SIDEBAR_ADD_TO_CHAT);
        let (id, look) = ("terminal-add-to-chat", ButtonVariant::Secondary);
        let add = button(id, label, look, ButtonSize::Sm, &self.theme)
            .debug_selector(move || id.to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|pane, _, _, cx| {
                    cx.stop_propagation();
                    pane.add_selection_to_chat(cx);
                }),
            );
        let place = div()
            .absolute()
            .left(left + px(INSET))
            .top(top.max(px(0.0)));
        Some(place.child(add).into_any_element())
    }
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = matches!(self.status, Status::Starting | Status::Reconnecting);
        let over_link = self.hover.is_some();
        div()
            .id("terminal-screen")
            .debug_selector(|| "terminal-screen".to_owned())
            .relative()
            .size_full()
            .min_h_0()
            .px(px(INSET))
            .pb(px(INSET))
            .bg(self.palette.surface)
            .cursor(if over_link {
                CursorStyle::PointingHand
            } else {
                CursorStyle::IBeam
            })
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_wheel))
            .child(self.render_screen(cx))
            .children(self.render_add_button(cx))
            .when(waiting, |el| {
                let mark = spinner(24.0, self.theme.text_tertiary());
                let middle = div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center();
                el.child(middle.child(mark))
            })
    }
}
