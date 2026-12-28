use super::*;

fn term(cols: usize, rows: usize, input: &str) -> Terminal {
    let mut t = Terminal::new(cols, rows);
    t.feed(input.as_bytes());
    t
}

/// Every line kept, from the oldest, without trailing spaces.
fn lines(t: &Terminal) -> Vec<String> {
    let (cols, rows) = t.screen.size();
    let range = t.screen.first_line()..t.screen.screen_line() + rows;
    range.map(|n| t.screen.text((n, 0), (n, cols))).collect()
}

fn style_at(t: &Terminal, x: usize, y: usize) -> Style {
    let row = t.screen.line(t.screen.screen_line() + y).expect("row");
    row.cells[x].style
}

#[test]
fn draws_wraps_and_keeps_scrollback() {
    let t = term(4, 2, "abcdef\r\ngh");
    assert_eq!(lines(&t), ["abcd", "ef", "gh"]);
    assert_eq!(
        t.screen.text((0, 0), (2, 4)),
        "abcdef\ngh",
        "wrapped rows join"
    );
    assert_eq!(t.screen.cursor(), (2, 1));
    // A bare line feed keeps the column.
    assert_eq!(lines(&term(6, 3, "ab\ncd")), ["ab", "  cd", ""]);
    // Filling the last column does not scroll until another character arrives.
    assert_eq!(lines(&term(3, 2, "abc")), ["abc", ""]);
    assert_eq!(lines(&term(3, 2, "abc\r\nd")), ["abc", "d"]);
    let mut t = term(4, 2, "");
    for i in 0..5_000 {
        t.feed(format!("{i}\r\n").as_bytes());
    }
    assert_eq!(lines(&t).len(), super::super::screen::SCROLLBACK + 2);
    assert_eq!(t.screen.first_line(), 4_999 - 1_000);
    t.feed(b"\x1b[3J");
    assert_eq!(lines(&t), ["4999", ""]);
}

#[test]
fn shelved_text_survives_a_cleared_screen() {
    let mut t = term(10, 3, "old\r\ntext\r\n");
    t.screen.shelve();
    t.feed(b"\x1b[2J\x1b[Hnew");
    assert_eq!(lines(&t)[..3], ["old", "text", "new"]);
}

#[test]
fn editing_commands_follow_the_cursor() {
    let on = |input: &str| {
        lines(&term(
            6,
            4,
            &format!("aaaaaa\r\nbbbbbb\r\ncccccc\r\ndddddd{input}"),
        ))
    };
    assert_eq!(on("\x1b[2;3H\x1b[K"), ["aaaaaa", "bb", "cccccc", "dddddd"]);
    assert_eq!(
        on("\x1b[2;3H\x1b[1K"),
        ["aaaaaa", "   bbb", "cccccc", "dddddd"]
    );
    assert_eq!(on("\x1b[2;3H\x1b[J"), ["aaaaaa", "bb", "", ""]);
    assert_eq!(on("\x1b[2;3H\x1b[1J"), ["", "   bbb", "cccccc", "dddddd"]);
    assert_eq!(
        on("\x1b[2;3H\x1b[2P"),
        ["aaaaaa", "bbbb", "cccccc", "dddddd"]
    );
    assert_eq!(
        on("\x1b[2;3H\x1b[2@x"),
        ["aaaaaa", "bbx bb", "cccccc", "dddddd"]
    );
    assert_eq!(
        on("\x1b[2;3H\x1b[2X"),
        ["aaaaaa", "bb  bb", "cccccc", "dddddd"]
    );
    assert_eq!(on("\x1b[2H\x1b[L"), ["aaaaaa", "", "bbbbbb", "cccccc"]);
    assert_eq!(on("\x1b[2H\x1b[M"), ["aaaaaa", "cccccc", "dddddd", ""]);
    // Inside a scroll region the rows around it stay put, and nothing joins the scrollback.
    assert_eq!(on("\x1b[2;3r\x1b[3H\n"), ["aaaaaa", "cccccc", "", "dddddd"]);
    assert_eq!(
        on("\x1b[2;3r\x1b[2H\x1bM"),
        ["aaaaaa", "", "bbbbbb", "dddddd"]
    );
    assert_eq!(
        on("\x1b[2;3r\x1b[?6h\x1b[9;9Hx"),
        ["aaaaaa", "bbbbbb", "cccccx", "dddddd"]
    );
    assert_eq!(lines(&term(6, 1, "a\x1b[4b")), ["aaaaa"]);
    assert_eq!(lines(&term(12, 1, "a\tb\x1b[Zc")), ["a       c"]);
}

#[test]
fn wide_and_combined_characters_keep_their_columns() {
    let t = term(6, 2, "a漢b");
    assert_eq!(t.screen.cursor(), (4, 0));
    // Overwriting half of a wide character removes all of it.
    assert_eq!(lines(&term(6, 1, "a漢b\x1b[1;3Hx")), ["a xb"]);
    assert_eq!(lines(&term(6, 1, "a漢b\x1b[1;2Hx")), ["ax b"]);
    // One that does not fit moves to the next row whole.
    let t = term(3, 2, "ab漢");
    assert_eq!(lines(&t), ["ab", "漢"]);
    assert_eq!(lines(&term(6, 1, "e\u{301}x")), ["e\u{301}x"]);
    assert_eq!(lines(&term(6, 1, "\u{301}")), [""]);
    // Characters split across reads, and broken ones.
    let mut t = Terminal::new(6, 1);
    for b in "é漢".bytes() {
        t.feed(&[b]);
    }
    t.feed(b"\xff\xe6A");
    assert_eq!(lines(&t), ["é漢\u{fffd}\u{fffd}A"]);
}

#[test]
fn colors_and_attributes() {
    let t = term(
        20,
        1,
        "\x1b[1;31;44ma\x1b[38;5;200mb\x1b[38;2;1;2;3mc\x1b[48:2::4:5:6md\x1b[0me\x1b[97;4:3mf\x1b[4:0;2mg",
    );
    let s = |x| style_at(&t, x, 0);
    assert_eq!(
        (s(0).fg, s(0).bg, s(0).attrs),
        (Color::Indexed(1), Color::Indexed(4), BOLD)
    );
    assert_eq!(s(1).fg, Color::Indexed(200));
    assert_eq!((s(2).fg, s(2).attrs), (Color::Rgb(1, 2, 3), BOLD));
    assert_eq!(s(3).bg, Color::Rgb(4, 5, 6));
    assert_eq!(s(4), Style::default());
    assert_eq!((s(5).fg, s(5).attrs), (Color::Indexed(15), UNDERLINE));
    assert_eq!(s(6).attrs, DIM);
    // Unfinished and out-of-range colors change nothing.
    let t = term(9, 1, "\x1b[38;5ma\x1b[38;2;999;0;0mb\x1b[38mc");
    assert!((0..3).all(|x| style_at(&t, x, 0).fg == Color::Default));
    // Erased cells take the current background.
    assert_eq!(
        style_at(&term(4, 1, "\x1b[41m\x1b[K"), 3, 0).bg,
        Color::Indexed(1)
    );
}

#[test]
fn full_screen_programs_leave_the_main_screen_alone() {
    let mut t = term(
        5,
        2,
        "one\r\ntwo\x1b[?1049h\x1b[2J\x1b[Hvim\x1b[?25l\x1b[?1h\x1b[?1002h\x1b[?1006h",
    );
    assert!(t.screen.is_alternate());
    assert!(!t.screen.modes.cursor_visible && t.screen.modes.app_cursor);
    t.feed(b"\r\n\n\n\n");
    assert_eq!(
        t.screen.screen_line(),
        0,
        "no scrollback from a full-screen program"
    );
    t.screen.resize(8, 3);
    t.feed(b"\x1b[?1049l\x1b[?25h!");
    assert!(!t.screen.is_alternate());
    assert_eq!(lines(&t), ["one", "two!", ""]);
}

#[test]
fn resizing_wraps_text_again_and_follows_the_cursor() {
    let mut t = term(10, 3, "$ long command\r\n$ ab");
    assert_eq!(lines(&t), ["$ long com", "mand", "$ ab"]);
    t.screen.resize(20, 3);
    assert_eq!(lines(&t), ["$ long command", "$ ab", ""]);
    assert_eq!(t.screen.cursor(), (4, 1));
    t.screen.resize(5, 3);
    assert_eq!(lines(&t), ["$ lon", "g com", "mand", "$ ab"]);
    assert_eq!(t.screen.cursor(), (4, 2));
    t.feed(b"c");
    assert!(lines(&t).contains(&"$ abc".to_owned()));
    // Shrinking keeps the cursor's row; growing brings lines back from the scrollback.
    let mut t = term(4, 4, "1\r\n2\r\n3\r\n4");
    t.screen.resize(4, 2);
    assert_eq!((lines(&t).len(), t.screen.cursor()), (4, (1, 1)));
    t.screen.resize(4, 4);
    assert_eq!((t.screen.screen_line(), t.screen.cursor()), (0, (1, 3)));
}

#[test]
fn answers_questions_but_never_repeats_output_as_input() {
    let ask = |q: &str| String::from_utf8(term(80, 24, q).take_replies()).expect("text");
    assert_eq!(ask("\x1b[6n"), "\x1b[1;1R");
    assert_eq!(ask("ab\x1b[?6n"), "\x1b[?1;3R");
    assert_eq!(
        ask("\x1b[5n\x1b[c\x1b[>c"),
        "\x1b[0n\x1b[?1;2c\x1b[>0;276;0c"
    );
    assert_eq!(ask("\x1b[?2004$p\x1b[?77$p"), "\x1b[?2004;2$y\x1b[?77;0$y");
    let mut t = term(8, 1, "");
    t.colors.bg = 0x01_02_ff;
    t.feed(b"\x1b]11;?\x07");
    assert_eq!(t.take_replies(), b"\x1b]11;rgb:0101/0202/ffff\x1b\\");
    // Titles, clipboard writes, and unknown requests are swallowed whole.
    for quiet in [
        "\x1b]0;rm -rf\x07",
        "\x1b]52;c;cm0gLXJm\x07",
        "\x1b]52;c;?\x1b\\",
        "\x1b[21t",
        "\x1bP$qm\x1b\\",
        "\x1b_payload\x1b\\",
        "\x05",
    ] {
        assert_eq!(ask(quiet), "", "{quiet:?}");
        assert_eq!(lines(&term(80, 1, quiet)), [""], "{quiet:?}");
    }
}

#[test]
fn folders_and_links_are_read_from_the_output() {
    let t = term(20, 1, "\x1b]7;file://host/tmp/a%20b\x07");
    assert_eq!(t.cwd.as_deref(), Some("/tmp/a b"));
    assert_eq!(term(20, 1, "\x1b]7;file://h/a%0ab\x07").cwd, None);
    let t = term(
        20,
        1,
        "\x1b]8;id=1;https://example.com/x\x1b\\go\x1b]8;;\x1b\\no",
    );
    assert_eq!(
        t.screen.link(style_at(&t, 0, 0)),
        Some("https://example.com/x")
    );
    assert_eq!(t.screen.link(style_at(&t, 2, 0)), None);
    let t = term(20, 1, "\x1b]8;;file:///etc/passwd\x07go");
    assert_eq!(t.screen.link(style_at(&t, 0, 0)), None);
}

#[test]
fn line_drawing_and_resets() {
    assert_eq!(lines(&term(6, 1, "\x1b(0lqk\x1b(Bq")), ["┌─┐q"]);
    let mut t = term(6, 2, "\x1b[31mred\x1b[?2004h\x1bc");
    assert_eq!(lines(&t), ["", ""]);
    assert!(!t.screen.modes.bracketed_paste);
    t.feed(b"\x1b[?7labcdefgh");
    assert_eq!(lines(&t), ["abcdeh", ""]);
}

#[test]
fn any_bytes_and_sizes_are_safe() {
    let mut seed = 0x9e37_79b9_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let parts: [&[u8]; 14] = [
        b"\x1b[",
        b"\x1b]",
        b"\x1b",
        b";",
        b"9",
        b"65535",
        b"?",
        b"H",
        b"r",
        b"\n",
        "漢".as_bytes(),
        "\u{301}".as_bytes(),
        b"\x1b[?1049h",
        b"\x1b[?1049l",
    ];
    for round in 0..60 {
        let mut t = Terminal::new(1 + round % 9, 1 + round % 5);
        for _ in 0..4_000 {
            match next() % 4 {
                0 => t.feed(parts[next() as usize % parts.len()]),
                1 => t.feed(&[(next() & 0xff) as u8]),
                2 => t.feed(&[0x40 + (next() % 0x3f) as u8]),
                _ if next() % 40 == 0 => {
                    t.screen.resize(next() as usize % 14, next() as usize % 7);
                }
                _ => t.feed(b"\x1b[3;"),
            }
            let ((cols, rows), (x, y)) = (t.screen.size(), t.screen.cursor());
            assert!(x < cols && y < rows);
        }
        let (_, rows) = t.screen.size();
        for n in t.screen.first_line()..t.screen.screen_line() + rows {
            let row = t.screen.line(n).expect("line");
            assert_eq!(row.cells.len(), t.screen.size().0);
        }
        lines(&t);
    }
}
