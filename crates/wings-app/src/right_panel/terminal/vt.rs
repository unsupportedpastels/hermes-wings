//! Reads a program's output and applies it to the [`Screen`].

use super::screen::{
    BOLD, Color, CursorShape, DIM, HIDDEN, INVERSE, ITALIC, STRIKE, Screen, Style, UNDERLINE,
};

const MAX_PARAMS: usize = 32;
const MAX_STRING: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi,
    /// An operating system command; `true` keeps its text.
    Text(bool),
    /// Escape seen inside such a command.
    TextEscape(bool),
}

/// Colors reported to programs that ask, as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Reported {
    pub(super) fg: u32,
    pub(super) bg: u32,
    pub(super) cursor: u32,
}

/// The terminal: its screen, the output parser, and replies waiting to be sent back.
pub(super) struct Terminal {
    pub(super) screen: Screen,
    pub(super) colors: Reported,
    /// The shell's folder, when it reports one.
    pub(super) cwd: Option<String>,
    replies: Vec<u8>,
    state: State,
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_need: usize,
    params: Vec<u16>,
    /// Bit `i` is set when parameter `i` followed a colon.
    colons: u32,
    prefix: u8,
    middle: u8,
    text: Vec<u8>,
}

impl Terminal {
    pub(super) fn new(cols: usize, rows: usize) -> Self {
        Self {
            screen: Screen::new(cols, rows),
            colors: Reported::default(),
            cwd: None,
            replies: Vec::new(),
            state: State::Ground,
            utf8: [0; 4],
            utf8_len: 0,
            utf8_need: 0,
            params: Vec::new(),
            colons: 0,
            prefix: 0,
            middle: 0,
            text: Vec::new(),
        }
    }

    /// Answers to questions programs asked since the last call.
    pub(super) fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        if self.utf8_need > 0 {
            if b & 0xc0 == 0x80 {
                self.utf8[self.utf8_len] = b;
                self.utf8_len += 1;
                if self.utf8_len == self.utf8_need {
                    self.utf8_need = 0;
                    let text = std::str::from_utf8(&self.utf8[..self.utf8_len]);
                    let c = text.ok().and_then(|t| t.chars().next());
                    self.screen.print(c.unwrap_or('\u{fffd}'));
                }
                return;
            }
            self.utf8_need = 0;
            self.screen.print('\u{fffd}');
        }
        match self.state {
            State::Text(keep) => self.text_byte(b, keep),
            State::TextEscape(keep) => {
                if keep {
                    self.finish_text();
                }
                self.state = State::Ground;
                if b != b'\\' {
                    self.escape();
                    self.byte(b);
                }
            }
            _ if b < 0x20 || b == 0x7f => self.control(b),
            State::Ground => self.ground(b),
            State::Escape => self.escape_byte(b),
            State::Csi => self.csi_byte(b),
        }
    }

    fn ground(&mut self, b: u8) {
        let need = match b {
            0x20..=0x7e => return self.screen.print(char::from(b)),
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return self.screen.print('\u{fffd}'),
        };
        (self.utf8[0], self.utf8_len, self.utf8_need) = (b, 1, need);
    }

    fn escape(&mut self) {
        self.state = State::Escape;
        self.params.clear();
        (self.colons, self.prefix, self.middle) = (0, 0, 0);
    }

    fn control(&mut self, b: u8) {
        match b {
            0x08 => self.screen.backspace(),
            b'\t' => self.screen.tab(true, 1),
            0x0a..=0x0c => self.screen.line_feed(),
            b'\r' => self.screen.carriage_return(),
            0x0e => self.screen.use_charset(1),
            0x0f => self.screen.use_charset(0),
            0x18 | 0x1a => self.state = State::Ground,
            0x1b => self.escape(),
            _ => {}
        }
    }

    fn escape_byte(&mut self, b: u8) {
        self.state = State::Ground;
        let s = &mut self.screen;
        match (self.middle, b) {
            (0, 0x20..=0x2f) => (self.middle, self.state) = (b, State::Escape),
            (_, 0x20..=0x2f) => self.state = State::Escape,
            (0, b'[') => self.state = State::Csi,
            (0, b']') => {
                self.text.clear();
                self.state = State::Text(true);
            }
            (0, b'P' | b'X' | b'^' | b'_') => self.state = State::Text(false),
            (0, b'7') => s.save_cursor(),
            (0, b'8') => s.restore_cursor(),
            (0, b'D') => s.index(),
            (0, b'E') => {
                s.carriage_return();
                s.index();
            }
            (0, b'H') => s.set_tab(),
            (0, b'M') => s.reverse_index(),
            (0, b'c') => s.reset(),
            (b'(', _) => s.set_charset(0, b == b'0'),
            (b')', _) => s.set_charset(1, b == b'0'),
            _ => {}
        }
    }

    fn text_byte(&mut self, b: u8, keep: bool) {
        match b {
            0x07 => {
                if keep {
                    self.finish_text();
                }
                self.state = State::Ground;
            }
            0x18 | 0x1a => self.state = State::Ground,
            0x1b => self.state = State::TextEscape(keep),
            _ if keep && self.text.len() < MAX_STRING => self.text.push(b),
            // Too long to be meant for this terminal: skip the rest without acting on it.
            _ if keep => self.state = State::Text(false),
            _ => {}
        }
    }

    /// Runs a completed operating system command. Requests to set the clipboard are ignored, so
    /// output can never put text there.
    fn finish_text(&mut self) {
        let raw = std::mem::take(&mut self.text);
        let raw = String::from_utf8_lossy(&raw);
        let (code, rest) = raw.split_once(';').unwrap_or((&raw, ""));
        match code {
            "7" => {
                if let Some(path) = file_url_path(rest) {
                    self.cwd = Some(path);
                }
            }
            "8" => {
                let uri = rest.split_once(';').map_or("", |(_, uri)| uri);
                let web = uri.starts_with("https://") || uri.starts_with("http://");
                self.screen.set_link(web.then(|| uri.to_owned()));
            }
            "10" | "11" | "12" if rest == "?" => {
                let color = match code {
                    "10" => self.colors.fg,
                    "11" => self.colors.bg,
                    _ => self.colors.cursor,
                };
                let [_, r, g, b] = color.to_be_bytes();
                let reply =
                    format!("\x1b]{code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\");
                self.replies.extend(reply.bytes());
            }
            _ => {}
        }
    }

    fn csi_byte(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                if self.params.is_empty() {
                    self.params.push(0);
                }
                if let Some(last) = self.params.last_mut() {
                    *last = last.saturating_mul(10).saturating_add(u16::from(b - b'0'));
                }
            }
            b';' | b':' => {
                if self.params.is_empty() {
                    self.params.push(0);
                }
                if self.params.len() < MAX_PARAMS {
                    if b == b':' {
                        self.colons |= 1 << self.params.len();
                    }
                    self.params.push(0);
                }
            }
            b'<'..=b'?' => self.prefix = b,
            0x20..=0x2f => self.middle = b,
            0x40..=0x7e => {
                self.state = State::Ground;
                self.csi(b);
            }
            _ => self.state = State::Ground,
        }
    }

    fn param(&self, i: usize) -> usize {
        self.params.get(i).copied().unwrap_or(0).into()
    }

    fn csi(&mut self, b: u8) {
        let (p, n) = (self.param(0), self.param(0).max(1));
        let step = n as isize;
        match (self.prefix, self.middle, b) {
            (0, 0, _) => {}
            (b'?', 0, b'h' | b'l') => {
                for i in 0..self.params.len() {
                    self.screen.set_private_mode(self.param(i), b == b'h');
                }
                return;
            }
            (b'?', 0, b'J') => return self.screen.erase_screen(p),
            (b'?', 0, b'K') => return self.screen.erase_line(p),
            (b'?', 0, b'n') if p == 6 => return self.report_cursor("?"),
            (b'?', b'$', b'p') => {
                let reply = format!("\x1b[?{p};{}$y", self.screen.private_mode(p));
                return self.replies.extend(reply.bytes());
            }
            (b'>', 0, b'c') => return self.replies.extend(b"\x1b[>0;276;0c"),
            (0, b'!', b'p') => return self.screen.soft_reset(),
            (0, b' ', b'q') => {
                self.screen.modes.shape = match p {
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Block,
                };
                return;
            }
            _ => return,
        }
        let s = &mut self.screen;
        match b {
            b'@' => s.insert_blanks(n),
            b'A' => s.move_by(0, -step),
            b'B' | b'e' => s.move_by(0, step),
            b'C' | b'a' => s.move_by(step, 0),
            b'D' => s.move_by(-step, 0),
            b'E' | b'F' => {
                s.move_by(0, if b == b'E' { step } else { -step });
                s.carriage_return();
            }
            b'G' | b'`' => s.go_to(Some(n - 1), None),
            b'H' | b'f' => {
                let x = self.params.get(1).copied().unwrap_or(1).max(1);
                s.go_to(Some(usize::from(x) - 1), Some(n - 1));
            }
            b'I' => s.tab(true, n),
            b'Z' => s.tab(false, n),
            b'J' => s.erase_screen(p),
            b'K' => s.erase_line(p),
            b'L' => s.insert_lines(n, false),
            b'M' => s.insert_lines(n, true),
            b'P' => s.delete_chars(n),
            b'S' => s.scroll_up(n),
            b'T' if self.params.len() < 2 => s.scroll_down(n),
            b'X' => s.erase_chars(n),
            b'b' => s.repeat(n),
            b'c' if p == 0 => self.replies.extend(b"\x1b[?1;2c"),
            b'd' => s.go_to(None, Some(n - 1)),
            b'g' if p == 0 || p == 3 => s.clear_tab(p == 3),
            b'h' | b'l' => {
                for &mode in &self.params {
                    s.set_mode(mode.into(), b == b'h');
                }
            }
            b'm' => self.style(),
            b'n' if p == 5 => self.replies.extend(b"\x1b[0n"),
            b'n' if p == 6 => self.report_cursor(""),
            b'r' => {
                let (_, rows) = s.size();
                let bottom = self.params.get(1).copied().filter(|b| *b > 0);
                s.set_region(n - 1, bottom.map_or(rows, usize::from) - 1);
            }
            b's' => s.save_cursor(),
            b't' if p == 18 => {
                let (cols, rows) = s.size();
                self.replies
                    .extend(format!("\x1b[8;{rows};{cols}t").bytes());
            }
            b'u' => s.restore_cursor(),
            _ => {}
        }
    }

    fn report_cursor(&mut self, mark: &str) {
        let (x, y) = self.screen.reported_cursor();
        self.replies.extend(format!("\x1b[{mark}{y};{x}R").bytes());
    }

    fn style(&mut self) {
        if self.params.is_empty() {
            self.params.push(0);
        }
        let mut i = 0;
        while i < self.params.len() {
            let p = self.params[i];
            let colon = |at: usize| at < MAX_PARAMS && self.colons & (1 << at) != 0;
            // Values joined by colons belong to one instruction.
            let mut end = i + 1;
            while end < self.params.len() && colon(end) {
                end += 1;
            }
            let link = self.screen.style_mut().link;
            let style = self.screen.style_mut();
            match p {
                0 => {
                    *style = Style {
                        link,
                        ..Style::default()
                    }
                }
                1 => style.attrs |= BOLD,
                2 => style.attrs |= DIM,
                3 => style.attrs |= ITALIC,
                4 if end > i + 1 && self.params[i + 1] == 0 => style.attrs &= !UNDERLINE,
                4 | 21 => style.attrs |= UNDERLINE,
                7 => style.attrs |= INVERSE,
                8 => style.attrs |= HIDDEN,
                9 => style.attrs |= STRIKE,
                22 => style.attrs &= !(BOLD | DIM),
                23 => style.attrs &= !ITALIC,
                24 => style.attrs &= !UNDERLINE,
                27 => style.attrs &= !INVERSE,
                28 => style.attrs &= !HIDDEN,
                29 => style.attrs &= !STRIKE,
                30..=37 => style.fg = Color::Indexed((p - 30) as u8),
                39 => style.fg = Color::Default,
                40..=47 => style.bg = Color::Indexed((p - 40) as u8),
                49 => style.bg = Color::Default,
                90..=97 => style.fg = Color::Indexed((p - 82) as u8),
                100..=107 => style.bg = Color::Indexed((p - 92) as u8),
                38 | 48 | 58 => {
                    let joined = end > i + 1;
                    let rest = if joined {
                        &self.params[i + 1..end]
                    } else {
                        &self.params[i + 1..]
                    };
                    let (color, used) = extended_color(rest, joined);
                    if !joined {
                        end = i + 1 + used;
                    }
                    match (p, color) {
                        (38, Some(color)) => style.fg = color,
                        (48, Some(color)) => style.bg = color,
                        _ => {}
                    }
                }
                _ => {}
            }
            i = end;
        }
    }
}

/// Reads `5;index` or `2;r;g;b`, with the optional color space id of the colon form.
fn extended_color(rest: &[u16], joined: bool) -> (Option<Color>, usize) {
    let byte = |v: u16| u8::try_from(v).ok();
    match rest {
        [5, n, ..] => (byte(*n).map(Color::Indexed), 2),
        [2, tail @ ..] => {
            let skip = usize::from(joined && tail.len() > 3);
            let color = match tail.get(skip..skip + 3) {
                Some(&[r, g, b]) => byte(r)
                    .zip(byte(g))
                    .zip(byte(b))
                    .map(|((r, g), b)| Color::Rgb(r, g, b)),
                _ => None,
            };
            (color, 4.min(rest.len()))
        }
        _ => (None, rest.len().min(1)),
    }
}

/// The folder in a `file://host/path` address.
fn file_url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let raw = rest.get(rest.find('/')?..)?.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(raw.len()), 0);
    while i < raw.len() {
        let pair = raw.get(i + 1..i + 3).filter(|_| raw[i] == b'%');
        let hex = pair.and_then(|h| std::str::from_utf8(h).ok());
        if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(b);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(out).ok()?;
    (!path.chars().any(char::is_control)).then_some(path)
}

#[cfg(test)]
#[path = "vt_tests.rs"]
mod tests;
