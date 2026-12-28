//! The terminal's grid of characters: what programs draw, with scrollback.

use std::collections::VecDeque;

use super::width::char_width;

/// Lines kept above the screen, as on Hermes Desktop.
pub(super) const SCROLLBACK: usize = 1_000;
pub(super) const MAX_COLS: usize = 2_000;
pub(super) const MAX_ROWS: usize = 1_000;
const MAX_LINKS: usize = 4_096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub(super) const BOLD: u8 = 1;
pub(super) const DIM: u8 = 2;
pub(super) const ITALIC: u8 = 4;
pub(super) const UNDERLINE: u8 = 8;
pub(super) const INVERSE: u8 = 16;
pub(super) const HIDDEN: u8 = 32;
pub(super) const STRIKE: u8 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Style {
    pub(super) fg: Color,
    pub(super) bg: Color,
    pub(super) attrs: u8,
    /// Index into the screen's links plus one; 0 for none.
    pub(super) link: u16,
}

/// One column. The second half of a wide character has width 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) c: char,
    /// Marks drawn over `c`; `\0` when absent.
    pub(super) marks: [char; 2],
    pub(super) width: u8,
    pub(super) style: Style,
}

impl Cell {
    fn blank(style: Style) -> Self {
        Self {
            c: ' ',
            marks: ['\0'; 2],
            width: 1,
            style: Style {
                bg: style.bg,
                ..Style::default()
            },
        }
    }
    fn is_empty(&self) -> bool {
        *self == Self::blank(Style::default())
    }
    pub(super) fn push_to(&self, out: &mut String) {
        if self.width > 0 {
            out.push(self.c);
            out.extend(self.marks.iter().filter(|m| **m != '\0'));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) cells: Vec<Cell>,
    /// The text continues on the next row.
    pub(super) wrapped: bool,
}

impl Row {
    fn blank(cols: usize, style: Style) -> Self {
        Self {
            cells: vec![Cell::blank(style); cols],
            wrapped: false,
        }
    }
    fn used(&self) -> usize {
        let last = self.cells.iter().rposition(|c| !c.is_empty());
        last.map_or(0, |i| i + 1)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Cursor {
    x: usize,
    y: usize,
    style: Style,
    /// The last column was just filled; the next character starts a new row.
    wrap: bool,
    origin: bool,
    /// Which of the two character sets draws lines, and which one is in use.
    drawing: [bool; 2],
    set: usize,
}

/// Which mouse events programs asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MouseMode {
    #[default]
    Off,
    Press,
    Click,
    Drag,
    Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Modes {
    pub(super) app_cursor: bool,
    pub(super) bracketed_paste: bool,
    pub(super) mouse: MouseMode,
    pub(super) mouse_sgr: bool,
    pub(super) focus_events: bool,
    pub(super) cursor_visible: bool,
    pub(super) shape: CursorShape,
    pub(super) reverse: bool,
    autowrap: bool,
    insert: bool,
    newline: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            app_cursor: false,
            bracketed_paste: false,
            mouse: MouseMode::Off,
            mouse_sgr: false,
            focus_events: false,
            cursor_visible: true,
            shape: CursorShape::Block,
            reverse: false,
            autowrap: true,
            insert: false,
            newline: false,
        }
    }
}

/// The main screen while a full-screen program uses the other one.
struct Parked {
    lines: Vec<Row>,
    cur: Cursor,
    saved: Cursor,
}

pub(super) struct Screen {
    cols: usize,
    rows: usize,
    lines: Vec<Row>,
    history: VecDeque<Row>,
    /// Lines that have scrolled out of `history`; gives every line a lasting number.
    dropped: usize,
    parked: Option<Parked>,
    cur: Cursor,
    saved: Cursor,
    top: usize,
    bottom: usize,
    pub(super) modes: Modes,
    tabs: Vec<bool>,
    links: Vec<String>,
    last: char,
}

impl Screen {
    pub(super) fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.clamp(2, MAX_COLS), rows.clamp(1, MAX_ROWS));
        Self {
            cols,
            rows,
            lines: vec![Row::blank(cols, Style::default()); rows],
            history: VecDeque::new(),
            dropped: 0,
            parked: None,
            cur: Cursor::default(),
            saved: Cursor::default(),
            top: 0,
            bottom: rows - 1,
            modes: Modes::default(),
            tabs: default_tabs(cols),
            links: Vec::new(),
            last: ' ',
        }
    }

    pub(super) fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }
    /// Cursor column and row on the screen.
    pub(super) fn cursor(&self) -> (usize, usize) {
        (self.cur.x, self.cur.y)
    }
    pub(super) fn is_alternate(&self) -> bool {
        self.parked.is_some()
    }
    /// Number of the oldest line kept.
    pub(super) fn first_line(&self) -> usize {
        self.dropped
    }
    /// Number of the screen's top line.
    pub(super) fn screen_line(&self) -> usize {
        self.dropped + self.history.len()
    }
    pub(super) fn line(&self, number: usize) -> Option<&Row> {
        let at = number.checked_sub(self.dropped)?;
        match at.checked_sub(self.history.len()) {
            Some(i) => self.lines.get(i),
            None => self.history.get(at),
        }
    }
    pub(super) fn link(&self, style: Style) -> Option<&str> {
        let at = usize::from(style.link).checked_sub(1)?;
        self.links.get(at).map(String::as_str)
    }

    pub(super) fn reset(&mut self) {
        let dropped = self.screen_line() + self.rows;
        *self = Self::new(self.cols, self.rows);
        self.dropped = dropped;
    }
    /// Returns modes to their defaults without clearing the screen.
    pub(super) fn soft_reset(&mut self) {
        self.modes = Modes::default();
        (self.top, self.bottom) = (0, self.rows - 1);
        self.cur.style = Style::default();
        (self.cur.origin, self.cur.drawing, self.cur.set) = (false, [false; 2], 0);
        self.saved = Cursor::default();
    }

    fn blank_row(&self) -> Row {
        Row::blank(self.cols, self.cur.style)
    }

    pub(super) fn print(&mut self, c: char) {
        let c = if self.cur.drawing[self.cur.set] {
            line_drawing(c)
        } else {
            c
        };
        let width = char_width(c);
        if width == 0 {
            return self.add_mark(c);
        }
        if self.cur.wrap || (width == 2 && self.cur.x + 1 >= self.cols) {
            if self.modes.autowrap {
                self.lines[self.cur.y].wrapped = true;
                self.cur.x = 0;
                self.index();
            } else {
                self.cur.x = self.cols - width;
            }
            self.cur.wrap = false;
        }
        if self.modes.insert {
            self.insert_blanks(width);
        }
        let (x, y) = (self.cur.x, self.cur.y);
        self.split_wide(y, x);
        self.split_wide(y, x + width);
        let cell = Cell {
            c,
            marks: ['\0'; 2],
            width: width as u8,
            style: self.cur.style,
        };
        let row = &mut self.lines[y].cells;
        row[x] = cell;
        if width == 2 {
            row[x + 1] = Cell {
                c: ' ',
                width: 0,
                ..cell
            };
        }
        self.last = c;
        self.cur.x += width;
        if self.cur.x >= self.cols {
            self.cur.x = self.cols - 1;
            self.cur.wrap = self.modes.autowrap;
        }
    }

    fn add_mark(&mut self, c: char) {
        let mut x = self.cur.x;
        if !self.cur.wrap {
            let Some(before) = x.checked_sub(1) else {
                return;
            };
            x = before;
        }
        let row = &mut self.lines[self.cur.y].cells;
        if row[x].width == 0 && x > 0 {
            x -= 1;
        }
        if let Some(slot) = row[x].marks.iter_mut().find(|m| **m == '\0') {
            *slot = c;
        }
    }

    /// Blanks a wide character that a write starting or ending at `x` would cut in half.
    fn split_wide(&mut self, y: usize, x: usize) {
        let row = &mut self.lines[y].cells;
        if x > 0 && x < row.len() && row[x].width == 0 {
            let style = row[x].style;
            row[x - 1] = Cell::blank(style);
            row[x] = Cell::blank(style);
        }
    }

    pub(super) fn repeat(&mut self, n: usize) {
        for _ in 0..n.min(self.cols * self.rows) {
            self.print(self.last);
        }
    }

    /// Moves down a row, scrolling at the bottom of the region.
    pub(super) fn index(&mut self) {
        self.cur.wrap = false;
        if self.cur.y == self.bottom {
            self.scroll_up(1);
        } else if self.cur.y + 1 < self.rows {
            self.cur.y += 1;
        }
    }
    pub(super) fn reverse_index(&mut self) {
        self.cur.wrap = false;
        if self.cur.y == self.top {
            self.scroll_down(1);
        } else {
            self.cur.y = self.cur.y.saturating_sub(1);
        }
    }
    pub(super) fn line_feed(&mut self) {
        self.index();
        if self.modes.newline {
            self.cur.x = 0;
        }
    }
    pub(super) fn carriage_return(&mut self) {
        (self.cur.x, self.cur.wrap) = (0, false);
    }
    pub(super) fn backspace(&mut self) {
        (self.cur.x, self.cur.wrap) = (self.cur.x.saturating_sub(1), false);
    }

    pub(super) fn scroll_up(&mut self, n: usize) {
        let blank = self.blank_row();
        for _ in 0..n.min(self.bottom - self.top + 1) {
            let row = self.lines.remove(self.top);
            self.lines.insert(self.bottom, blank.clone());
            if self.top == 0 && self.parked.is_none() {
                self.keep(row);
            }
        }
    }
    /// Moves what is shown into the scrollback, before a program that starts by clearing it.
    #[cfg(any(windows, test))]
    pub(super) fn shelve(&mut self) {
        self.scroll_up(self.cur.y);
        self.go_to(Some(0), Some(0));
    }
    fn keep(&mut self, row: Row) {
        self.history.push_back(row);
        while self.history.len() > SCROLLBACK {
            self.history.pop_front();
            self.dropped += 1;
        }
    }
    pub(super) fn scroll_down(&mut self, n: usize) {
        let blank = self.blank_row();
        for _ in 0..n.min(self.bottom - self.top + 1) {
            self.lines.remove(self.bottom);
            self.lines.insert(self.top, blank.clone());
        }
    }

    /// Moves to a column and row counted from the scroll region when origin mode is on.
    pub(super) fn go_to(&mut self, x: Option<usize>, y: Option<usize>) {
        self.cur.wrap = false;
        if let Some(x) = x {
            self.cur.x = x.min(self.cols - 1);
        }
        if let Some(y) = y {
            self.cur.y = if self.cur.origin {
                (y + self.top).min(self.bottom)
            } else {
                y.min(self.rows - 1)
            };
        }
    }
    pub(super) fn move_by(&mut self, dx: isize, dy: isize) {
        self.cur.wrap = false;
        self.cur.x = self.cur.x.saturating_add_signed(dx).min(self.cols - 1);
        let y = self.cur.y;
        let floor = if y >= self.top { self.top } else { 0 };
        let ceiling = if y <= self.bottom {
            self.bottom
        } else {
            self.rows - 1
        };
        self.cur.y = y.saturating_add_signed(dy).clamp(floor, ceiling);
    }
    /// The cursor position reported to programs, counted from 1.
    pub(super) fn reported_cursor(&self) -> (usize, usize) {
        let top = if self.cur.origin { self.top } else { 0 };
        (self.cur.x + 1, self.cur.y.saturating_sub(top) + 1)
    }

    pub(super) fn tab(&mut self, forward: bool, n: usize) {
        self.cur.wrap = false;
        for _ in 0..n.min(self.cols) {
            self.cur.x = if forward {
                let next = (self.cur.x + 1..self.cols).find(|&i| self.tabs[i]);
                next.unwrap_or(self.cols - 1)
            } else {
                (0..self.cur.x).rev().find(|&i| self.tabs[i]).unwrap_or(0)
            };
        }
    }
    pub(super) fn set_tab(&mut self) {
        self.tabs[self.cur.x] = true;
    }
    pub(super) fn clear_tab(&mut self, all: bool) {
        if all {
            self.tabs.fill(false);
        } else {
            self.tabs[self.cur.x] = false;
        }
    }

    fn blank_cells(&mut self, y: usize, from: usize, to: usize) {
        self.split_wide(y, from);
        self.split_wide(y, to);
        let cell = Cell::blank(self.cur.style);
        self.lines[y].cells[from..to].fill(cell);
        if to == self.cols {
            self.lines[y].wrapped = false;
        }
    }
    /// Erases part of the screen: 0 after the cursor, 1 before it, 2 everything, 3 scrollback.
    pub(super) fn erase_screen(&mut self, what: usize) {
        let (y, rows) = (self.cur.y, self.rows);
        match what {
            0 => {
                self.erase_line(0);
                (y + 1..rows).for_each(|y| self.blank_cells(y, 0, self.cols));
            }
            1 => {
                (0..y).for_each(|y| self.blank_cells(y, 0, self.cols));
                self.erase_line(1);
            }
            2 => (0..rows).for_each(|y| self.blank_cells(y, 0, self.cols)),
            3 if self.parked.is_none() => {
                self.dropped += self.history.len();
                self.history.clear();
            }
            _ => {}
        }
        self.cur.wrap = false;
    }
    pub(super) fn erase_line(&mut self, what: usize) {
        let (x, y) = (self.cur.x, self.cur.y);
        match what {
            0 => self.blank_cells(y, x, self.cols),
            1 => self.blank_cells(y, 0, x + 1),
            2 => self.blank_cells(y, 0, self.cols),
            _ => {}
        }
        self.cur.wrap = false;
    }
    pub(super) fn erase_chars(&mut self, n: usize) {
        let (x, y) = (self.cur.x, self.cur.y);
        self.blank_cells(y, x, (x + n.max(1)).min(self.cols));
        self.cur.wrap = false;
    }
    pub(super) fn insert_blanks(&mut self, n: usize) {
        let (x, y) = (self.cur.x, self.cur.y);
        self.split_wide(y, x);
        let (n, blank) = (n.min(self.cols - x), Cell::blank(self.cur.style));
        self.split_wide(y, self.cols - n);
        let row = &mut self.lines[y].cells;
        row.truncate(self.cols - n);
        row.splice(x..x, std::iter::repeat_n(blank, n));
        self.cur.wrap = false;
    }
    pub(super) fn delete_chars(&mut self, n: usize) {
        let (x, y) = (self.cur.x, self.cur.y);
        let n = n.min(self.cols - x);
        self.split_wide(y, x);
        self.split_wide(y, x + n);
        let (cols, blank) = (self.cols, Cell::blank(self.cur.style));
        let row = &mut self.lines[y].cells;
        row.drain(x..x + n);
        row.resize(cols, blank);
        self.cur.wrap = false;
    }
    pub(super) fn insert_lines(&mut self, n: usize, delete: bool) {
        if !(self.top..=self.bottom).contains(&self.cur.y) {
            return;
        }
        let blank = self.blank_row();
        for _ in 0..n.min(self.bottom - self.cur.y + 1) {
            let (from, to) = if delete {
                (self.cur.y, self.bottom)
            } else {
                (self.bottom, self.cur.y)
            };
            self.lines.remove(from);
            self.lines.insert(to, blank.clone());
        }
        self.carriage_return();
    }
    pub(super) fn set_region(&mut self, top: usize, bottom: usize) {
        let bottom = bottom.min(self.rows - 1);
        if top < bottom {
            (self.top, self.bottom) = (top, bottom);
            self.go_to(Some(0), Some(0));
        }
    }

    pub(super) fn style_mut(&mut self) -> &mut Style {
        &mut self.cur.style
    }
    pub(super) fn set_link(&mut self, uri: Option<String>) {
        self.cur.style.link = match uri {
            None => 0,
            Some(uri) => {
                let known = self.links.iter().rposition(|l| *l == uri);
                let at = known.or_else(|| {
                    (self.links.len() < MAX_LINKS).then(|| {
                        self.links.push(uri);
                        self.links.len() - 1
                    })
                });
                at.map_or(0, |i| i as u16 + 1)
            }
        };
    }
    pub(super) fn set_charset(&mut self, slot: usize, drawing: bool) {
        self.cur.drawing[slot] = drawing;
    }
    pub(super) fn use_charset(&mut self, slot: usize) {
        self.cur.set = slot;
    }
    pub(super) fn save_cursor(&mut self) {
        self.saved = self.cur;
    }
    pub(super) fn restore_cursor(&mut self) {
        self.cur = self.saved;
        self.cur.x = self.cur.x.min(self.cols - 1);
        self.cur.y = self.cur.y.min(self.rows - 1);
    }

    fn use_alternate(&mut self, on: bool, clear: bool) {
        if on && self.parked.is_none() {
            let blank = vec![Row::blank(self.cols, Style::default()); self.rows];
            self.parked = Some(Parked {
                lines: std::mem::replace(&mut self.lines, blank),
                cur: self.cur,
                saved: self.saved,
            });
        } else if !on && let Some(main) = self.parked.take() {
            (self.lines, self.saved) = (main.lines, main.saved);
        }
        if on && clear {
            self.erase_screen(2);
        }
    }

    pub(super) fn set_mode(&mut self, mode: usize, on: bool) {
        match mode {
            4 => self.modes.insert = on,
            20 => self.modes.newline = on,
            _ => {}
        }
    }
    /// Sets one of the terminal's private modes.
    pub(super) fn set_private_mode(&mut self, mode: usize, on: bool) {
        let mouse = |kind| if on { kind } else { MouseMode::Off };
        let m = &mut self.modes;
        match mode {
            1 => m.app_cursor = on,
            5 => m.reverse = on,
            6 => {
                self.cur.origin = on;
                self.go_to(Some(0), Some(0));
            }
            7 => m.autowrap = on,
            9 => m.mouse = mouse(MouseMode::Press),
            25 => m.cursor_visible = on,
            47 | 1047 => self.use_alternate(on, false),
            1000 => m.mouse = mouse(MouseMode::Click),
            1002 => m.mouse = mouse(MouseMode::Drag),
            1003 => m.mouse = mouse(MouseMode::Motion),
            1004 => m.focus_events = on,
            1006 => m.mouse_sgr = on,
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            1049 if on => {
                self.save_cursor();
                self.use_alternate(true, true);
            }
            1049 => {
                self.use_alternate(false, false);
                self.restore_cursor();
            }
            2004 => m.bracketed_paste = on,
            _ => {}
        }
    }
    /// Reports a private mode: 1 set, 2 reset, 0 unknown.
    pub(super) fn private_mode(&self, mode: usize) -> u8 {
        let m = &self.modes;
        let on = match mode {
            1 => m.app_cursor,
            5 => m.reverse,
            6 => self.cur.origin,
            7 => m.autowrap,
            9 => m.mouse == MouseMode::Press,
            25 => m.cursor_visible,
            47 | 1047 | 1049 => self.is_alternate(),
            1000 => m.mouse == MouseMode::Click,
            1002 => m.mouse == MouseMode::Drag,
            1003 => m.mouse == MouseMode::Motion,
            1004 => m.focus_events,
            1006 => m.mouse_sgr,
            2004 => m.bracketed_paste,
            _ => return 0,
        };
        if on { 1 } else { 2 }
    }

    /// Changes the size, wrapping the main screen's text again to the new width.
    pub(super) fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.clamp(2, MAX_COLS), rows.clamp(1, MAX_ROWS));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let history = std::mem::take(&mut self.history);
        let (lines, cur) = match &mut self.parked {
            Some(main) => (std::mem::take(&mut main.lines), main.cur),
            None => (std::mem::take(&mut self.lines), self.cur),
        };
        let at = (history.len() + cur.y, cur.x);
        let all = history.into_iter().chain(lines);
        let (mut all, (line, x)) = rewrap(all, at, cols);
        let start = all.len().saturating_sub(rows).min(line);
        let mut lines = all.split_off(start);
        lines.resize(rows, Row::blank(cols, Style::default()));
        let extra = all.len().saturating_sub(SCROLLBACK);
        self.dropped += extra;
        self.history = all.into_iter().skip(extra).collect();
        let cur = Cursor {
            x: x.min(cols - 1),
            y: (line - start).min(rows - 1),
            wrap: false,
            ..cur
        };
        (self.cols, self.rows) = (cols, rows);
        if let Some(main) = &mut self.parked {
            (main.lines, main.cur) = (lines, cur);
            let blank = Row::blank(cols, Style::default());
            for row in &mut self.lines {
                row.cells.resize(cols, blank.cells[0]);
            }
            self.lines.resize(rows, blank);
            (0..rows).for_each(|y| self.mend_edge(y));
        } else {
            (self.lines, self.cur) = (lines, cur);
        }
        for cur in [&mut self.cur, &mut self.saved] {
            (cur.x, cur.y, cur.wrap) = (cur.x.min(cols - 1), cur.y.min(rows - 1), false);
        }
        (self.top, self.bottom) = (0, rows - 1);
        let old = std::mem::replace(&mut self.tabs, default_tabs(cols));
        self.tabs.iter_mut().zip(old).for_each(|(t, was)| *t = was);
    }

    /// Blanks the first half of a wide character whose second half was cut off.
    fn mend_edge(&mut self, y: usize) {
        if let Some(last) = self.lines[y].cells.last_mut()
            && last.width == 2
        {
            *last = Cell::blank(last.style);
        }
    }

    /// The text from one `(line, column)` up to another, joining wrapped rows.
    pub(super) fn text(&self, from: (usize, usize), to: (usize, usize)) -> String {
        let mut out = String::new();
        for number in from.0.max(self.dropped)..=to.0 {
            let Some(row) = self.line(number) else { break };
            let start = if number == from.0 { from.1 } else { 0 };
            let end = if number == to.0 { to.1 } else { self.cols };
            let end = end.min(row.cells.len());
            let mut text = String::new();
            for cell in row.cells.get(start..end).unwrap_or_default() {
                cell.push_to(&mut text);
            }
            let continues = row.wrapped && number != to.0;
            out.push_str(if continues {
                &text
            } else {
                text.trim_end_matches(' ')
            });
            if number != to.0 && !continues {
                out.push('\n');
            }
        }
        out
    }
}

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|i| i % 8 == 0 && i > 0).collect()
}

/// Wraps rows to `cols` columns, following the cursor at `(row, column)`.
fn rewrap(
    rows: impl Iterator<Item = Row>,
    at: (usize, usize),
    cols: usize,
) -> (Vec<Row>, (usize, usize)) {
    let mut out: Vec<Row> = Vec::new();
    let (mut cells, mut mark, mut cursor): (Vec<Cell>, Option<usize>, _) =
        (Vec::new(), None, (0, 0));
    let mut rows = rows.enumerate().peekable();
    while let Some((i, row)) = rows.next() {
        let used = if row.wrapped {
            row.cells.len()
        } else {
            row.used()
        };
        if i == at.0 {
            mark = Some(cells.len() + at.1);
        }
        cells.extend(&row.cells[..used]);
        if row.wrapped && rows.peek().is_some() {
            continue;
        }
        let first = out.len();
        let mut line = Row::default();
        for (n, cell) in cells.iter().enumerate() {
            if cell.width > 0 && line.cells.len() + usize::from(cell.width) > cols {
                line.cells.resize(cols, Cell::blank(Style::default()));
                line.wrapped = true;
                out.push(std::mem::take(&mut line));
            }
            if mark == Some(n) {
                cursor = (out.len(), line.cells.len());
            }
            line.cells.push(*cell);
        }
        if let Some(mark) = mark.take()
            && mark >= cells.len()
        {
            cursor = (out.len(), line.cells.len() + mark - cells.len());
        }
        debug_assert!(out.len() >= first);
        line.cells.resize(cols, Cell::blank(Style::default()));
        out.push(line);
        cells.clear();
    }
    // Empty rows under the cursor give way before text scrolls off the top.
    while out.len() > cursor.0 + 1 && out.last().is_some_and(|r| r.used() == 0) {
        out.pop();
    }
    (out, cursor)
}

fn line_drawing(c: char) -> char {
    const TABLE: [char; 31] = [
        '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─',
        '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    let at = u32::from(c).wrapping_sub(0x60) as usize;
    TABLE.get(at).copied().unwrap_or(c)
}
