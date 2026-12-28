//! Turns a terminal's text back into the codes that draw it, to show it again after a relaunch
//! (Desktop `terminal/revive-snapshot.ts`).

use super::screen::{
    BOLD, Color, DIM, HIDDEN, INVERSE, ITALIC, Row, STRIKE, Screen, Style, UNDERLINE,
};

/// Most lines and characters kept of one terminal.
const MAX_LINES: usize = 200;
const MAX_CHARS: usize = 48_000;
/// A prompt set apart by a blank line is at most this tall.
const MAX_PROMPT_LINES: usize = 3;

fn codes(style: Style) -> String {
    let mut out = String::from("\x1b[0");
    let attrs = [
        (BOLD, 1),
        (DIM, 2),
        (ITALIC, 3),
        (UNDERLINE, 4),
        (INVERSE, 7),
        (HIDDEN, 8),
        (STRIKE, 9),
    ];
    for (bit, code) in attrs {
        if style.attrs & bit != 0 {
            out.push_str(&format!(";{code}"));
        }
    }
    for (color, base) in [(style.fg, 38), (style.bg, 48)] {
        match color {
            Color::Default => {}
            Color::Indexed(i) => out.push_str(&format!(";{base};5;{i}")),
            Color::Rgb(r, g, b) => out.push_str(&format!(";{base};2;{r};{g};{b}")),
        }
    }
    out.push('m');
    out
}

fn push_row(row: &Row, out: &mut String) {
    let blank = |c: &super::screen::Cell| c.c == ' ' && c.style.bg == Color::Default;
    let end = if row.wrapped {
        row.cells.len()
    } else {
        row.cells
            .iter()
            .rposition(|c| !blank(c))
            .map_or(0, |i| i + 1)
    };
    let mut style = Style::default();
    for cell in row.cells[..end].iter().filter(|c| c.width > 0) {
        // Links are left out: their addresses are not part of the text.
        let own = Style {
            link: 0,
            ..cell.style
        };
        if own != style {
            out.push_str(&codes(own));
            style = own;
        }
        cell.push_to(out);
    }
    if style != Style::default() {
        out.push_str("\x1b[0m");
    }
}

/// One line as drawn and as plain text.
struct Line {
    drawn: String,
    plain: String,
}

fn lines(screen: &Screen) -> Vec<Line> {
    let last = screen.screen_line() + screen.size().1;
    let mut out: Vec<Line> = Vec::new();
    let mut continues = false;
    for number in screen.first_line()..last {
        let Some(row) = screen.line(number) else {
            continue;
        };
        if !continues {
            out.push(Line {
                drawn: String::new(),
                plain: String::new(),
            });
        }
        if let Some(line) = out.last_mut() {
            push_row(row, &mut line.drawn);
            row.cells.iter().for_each(|c| c.push_to(&mut line.plain));
        }
        continues = row.wrapped;
    }
    let extra = out.len().saturating_sub(MAX_LINES);
    out.drain(..extra);
    out
}

fn is_blank(line: &Line) -> bool {
    // A lone percent sign is how zsh marks an unfinished line.
    line.plain.chars().all(|c| c.is_whitespace() || c == '%')
}

/// The recent text without the prompt waiting at its end, which the new shell prints again.
/// Empty when there is nothing worth keeping: only the same prompt over and over.
pub(super) fn save(screen: &Screen) -> String {
    let mut lines = lines(screen);
    while lines.last().is_some_and(is_blank) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let gap = lines.iter().rposition(is_blank);
    let keep = gap
        .filter(|gap| lines.len() - 1 - gap <= MAX_PROMPT_LINES)
        .unwrap_or(lines.len() - 1);
    lines.truncate(keep);
    let mut shown = lines
        .iter()
        .filter(|l| !is_blank(l))
        .map(|l| l.plain.trim());
    let Some(first) = shown.next() else {
        return String::new();
    };
    if lines.len() > 1 && shown.all(|l| l == first) {
        return String::new();
    }
    let mut size = 0;
    let fits = lines.iter().rev().take_while(|l| {
        size += l.drawn.chars().count() + 2;
        size <= MAX_CHARS
    });
    let from = lines.len() - fits.count();
    let kept: Vec<&str> = lines[from..].iter().map(|l| l.drawn.as_str()).collect();
    kept.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::super::vt::Terminal;
    use super::*;

    fn after(text: &str) -> String {
        let mut vt = Terminal::new(20, 6);
        vt.feed(text.as_bytes());
        save(&vt.screen)
    }

    #[test]
    fn text_and_colors_come_back_without_the_waiting_prompt() {
        let run = "$ ls\r\n\x1b[1;34mdir\x1b[0m \x1b[48;2;1;2;3mx\x1b[0m\r\n$ ";
        let saved = after(run);
        assert!(!saved.ends_with("$ "), "{saved:?}");
        let (mut old, mut new) = (Terminal::new(20, 6), Terminal::new(20, 6));
        old.feed(run.as_bytes());
        new.feed(saved.as_bytes());
        for y in 0..2 {
            let cells = |vt: &Terminal| vt.screen.line(y).expect("row").cells.clone();
            assert_eq!(cells(&old), cells(&new), "row {y}");
        }
        // A prompt set apart by a blank line goes with its first lines.
        assert_eq!(after("$ a\r\nout\r\n\r\n~/work\r\n> "), "$ a\r\nout");
        // A long line is stored as one, so it fits a window of another width.
        assert_eq!(
            after("0123456789012345678901234\r\n$ "),
            "0123456789012345678901234"
        );
    }

    #[test]
    fn idle_terminals_keep_nothing() {
        assert_eq!(after(""), "");
        assert_eq!(after("$ "), "");
        assert_eq!(after("$ \r\n$ \r\n$ "), "");
        assert_ne!(after("$ ls\r\n$ "), "");
    }

    #[test]
    fn size_is_bounded() {
        let mut vt = Terminal::new(500, 6);
        for n in 0..900 {
            vt.feed(format!("{n} {}\r\n", "é".repeat(400)).as_bytes());
        }
        let saved = save(&vt.screen);
        assert!(saved.chars().count() <= MAX_CHARS);
        assert!(saved.contains("898 é"));
        assert!(saved.split("\r\n").count() <= MAX_LINES);
    }
}
