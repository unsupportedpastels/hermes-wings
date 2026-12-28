use gpui::{Entity, EntityInputHandler, Modifiers, TestAppContext, VisualTestContext};

use super::*;

fn at(text: &str, caret: Pos) -> Buffer {
    let mut b = Buffer::new(text);
    b.place(caret, false);
    b
}

#[test]
fn untouched_text_comes_back_byte_for_byte() {
    for text in [
        "",
        "a",
        "a\n",
        "\r\n",
        "a\r\nb\nc\r\n",
        "lone\rreturn\n",
        "\u{feff}mark\r\n\r\n",
        "tab\t\u{0}x",
    ] {
        let b = Buffer::new(text);
        assert_eq!(b.text(), text);
        assert!(b.is_text(text) && !b.is_text("other"));
    }
}

#[test]
fn new_lines_end_like_the_ones_around_them() {
    let mut b = at("a\r\nb\nc", (0, 1));
    b.new_line();
    assert_eq!(b.text(), "a\r\n\r\nb\nc");
    let mut b = at("a\r\nb\nc", (1, 1));
    b.insert("x\r\ny\rz", false);
    assert_eq!(b.text(), "a\r\nbx\ny\nz\nc");
    let mut b = at("a\r\nend", (1, 3));
    b.new_line();
    assert_eq!(b.text(), "a\r\nend\r\n");
}

#[test]
fn undo_and_redo_restore_text_and_mixed_endings() {
    let text = "one\r\n  two\nthree\r\n";
    let mut b = at(text, (1, 5));
    b.new_line();
    assert_eq!(b.caret, (2, 2), "the indentation is kept");
    for c in ["a", "b", "c"] {
        b.insert(c, true);
    }
    b.anchor = (0, 1);
    b.delete(Move::Left);
    assert_eq!(b.text(), "o\nthree\r\n");
    let last = b.text();
    b.undo();
    assert_eq!(b.text(), "one\r\n  two\n  abc\nthree\r\n");
    b.undo();
    assert_eq!(
        b.text(),
        "one\r\n  two\n  \nthree\r\n",
        "a word is one step"
    );
    b.undo();
    assert!(b.is_text(text));
    b.undo();
    assert!(b.is_text(text), "nothing before the start");
    for _ in 0..9 {
        b.redo();
    }
    assert_eq!(b.text(), last);
}

#[test]
fn the_caret_never_lands_inside_a_character() {
    let mut b = at("é👩‍👩‍👧x\nab", (0, 0));
    b.go(Move::Right, false);
    b.go(Move::Right, false);
    assert_eq!(b.caret.1, "é👩‍👩‍👧".len());
    b.go(Move::Right, false);
    b.go(Move::Down(1), false);
    assert_eq!(b.caret, (1, 2));
    b.go(Move::Up(1), false);
    assert_eq!(b.caret.1, "é👩‍👩‍👧x".len(), "the column is remembered");
    b.place((0, 1), false);
    assert_eq!(b.caret, (0, 0));
    b.place((9, 9), false);
    assert_eq!(b.caret, (1, 2));
    b.delete(Move::WordLeft);
    assert_eq!(b.line(1), "");
}

#[test]
fn indenting_works_on_the_selected_lines() {
    let mut b = at("a\n\nb\r\nc", (0, 1));
    b.place((3, 0), true);
    b.indent(false);
    assert_eq!(b.text(), "  a\n\n  b\r\nc");
    b.indent(true);
    assert_eq!(b.text(), "a\n\nb\r\nc");
}

#[test]
fn colored_parts_are_cut_at_line_ends() {
    let b = Buffer::new("ab\r\ncd\nef");
    let parts = vec![(0..1, 'x'), (1..8, 'y'), (8..9, 'z')];
    let want = [
        vec![(0..1, 'x'), (1..2, 'y')],
        vec![(0..2, 'y')],
        vec![(0..1, 'y'), (1..2, 'z')],
    ];
    assert_eq!(b.by_line(parts), want);
}

#[gpui::test]
fn tabs_and_control_characters_map_back_to_the_text(cx: &mut TestAppContext) {
    let line = "\ta\u{1}b";
    let display = Display::new(line);
    assert_eq!(display.text, "    a\u{fffd}b");
    let (editor, mut v) = open(cx, line);
    v.update(|_, cx| {
        let row = &editor.read(cx).rows[0];
        for (col, index) in [0, 4, 5, 8, 9].into_iter().enumerate() {
            assert_eq!(display.index(col), index);
            assert_eq!(row.hit(row.x(col)), (0, col), "{col}");
        }
    });
}

fn open(cx: &mut TestAppContext, text: &str) -> (Entity<CodeEditor>, VisualTestContext) {
    let text = text.to_owned();
    let window =
        cx.add_window(move |window, cx| CodeEditor::new(&text, Theme::light(), window, cx));
    let editor = window.root(cx).expect("editor");
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.update(|window, cx| {
        window.activate_window();
        let focus = editor.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();
    (editor, vcx)
}

#[gpui::test]
fn only_lines_on_screen_are_laid_out(cx: &mut TestAppContext) {
    let (editor, mut vcx) = open(cx, &"line\n".repeat(200_000));
    let drawn = |vcx: &mut VisualTestContext| vcx.update(|_, cx| editor.read(cx).drawn());
    assert!(drawn(&mut vcx) < 200);
    let end = if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    };
    vcx.simulate_keystrokes(end);
    vcx.simulate_input("x");
    assert!(drawn(&mut vcx) < 200);
    let last = vcx.update(|_, cx| {
        let editor = editor.read(cx);
        (
            editor.buffer.line(200_000).to_owned(),
            editor.rows.last().map(|r| r.line),
        )
    });
    assert_eq!(
        last,
        ("x".to_owned(), Some(200_000)),
        "the caret stays in sight"
    );
}

#[gpui::test]
fn typing_composing_and_clicking_change_the_text(cx: &mut TestAppContext) {
    let (editor, mut vcx) = open(cx, "ab\ncd");
    vcx.simulate_input("X");
    let text = |vcx: &mut VisualTestContext| vcx.update(|_, cx| editor.read(cx).text());
    assert_eq!(text(&mut vcx), "Xab\ncd");
    vcx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            e.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            e.replace_and_mark_text_in_range(None, "nih", None, window, cx);
            assert_eq!(e.marked_text_range(window, cx), Some(1..4));
            e.replace_text_in_range(None, "你", window, cx);
            assert_eq!(e.marked, None);
        });
    });
    assert_eq!(text(&mut vcx), "X你ab\ncd");
    // Far right of the second line, then select back over the line break.
    vcx.simulate_click(point(px(400.0), px(LINE_PX * 1.5)), Modifiers::default());
    vcx.simulate_input("!");
    vcx.simulate_click(
        point(px(gutter_px(2) + INSET_PX), px(LINE_PX * 0.5)),
        Modifiers::shift(),
    );
    vcx.simulate_keystrokes("backspace");
    assert_eq!(text(&mut vcx), "");
    vcx.update(|_, cx| editor.update(cx, |e, _| e.set_locked(true)));
    vcx.simulate_input("no");
    vcx.simulate_keystrokes("enter");
    assert_eq!(text(&mut vcx), "");
}

#[gpui::test]
fn edit_menu_actions_and_macos_ctrl_keys_work(cx: &mut TestAppContext) {
    let (editor, mut vcx) = open(cx, "foo bar\nbaz");
    let text = |vcx: &mut VisualTestContext| vcx.update(|_, cx| editor.read(cx).text());
    let send_mac = |vcx: &mut VisualTestContext, spec: &'static str| {
        let ev = KeyDownEvent {
            keystroke: gpui::Keystroke::parse(spec).unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        vcx.update(|w, cx| editor.update(cx, |e, cx| e.on_key_for(&ev, true, w, cx)));
        vcx.run_until_parked();
    };
    // Actions: SelectAll, Copy, Cut, Paste.
    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    vcx.dispatch_action(Cut);
    assert_eq!(text(&mut vcx), "");
    vcx.dispatch_action(Paste);
    assert_eq!(text(&mut vcx), "foo bar\nbaz");

    // macOS Ctrl keys: A/E/B/F/D/H/K/U/W/T/Y.
    vcx.update(|w, cx| {
        editor.update(cx, |e, cx| {
            e.buffer.place((0, 0), false);
            e.moved(cx);
            let _ = w;
        });
    });
    send_mac(&mut vcx, "ctrl-f");
    send_mac(&mut vcx, "ctrl-d");
    assert_eq!(text(&mut vcx), "fo bar\nbaz");
    send_mac(&mut vcx, "ctrl-h");
    assert_eq!(text(&mut vcx), "o bar\nbaz");
    send_mac(&mut vcx, "ctrl-e");
    send_mac(&mut vcx, "ctrl-b");
    send_mac(&mut vcx, "ctrl-t");
    assert_eq!(text(&mut vcx), "o bra\nbaz");
    send_mac(&mut vcx, "ctrl-w");
    assert_eq!(text(&mut vcx), "o \nbaz");
    send_mac(&mut vcx, "ctrl-a");
    send_mac(&mut vcx, "ctrl-y");
    assert_eq!(text(&mut vcx), "brao \nbaz");
    send_mac(&mut vcx, "ctrl-k");
    assert_eq!(text(&mut vcx), "bra\nbaz");
    send_mac(&mut vcx, "ctrl-u");
    assert_eq!(text(&mut vcx), "\nbaz");
    // Ctrl+A moves to line start on macOS (does not select all).
    send_mac(&mut vcx, "ctrl-n");
    send_mac(&mut vcx, "ctrl-e");
    send_mac(&mut vcx, "ctrl-a");
    let has_sel = vcx.update(|_, cx| editor.read(cx).buffer.has_selection());
    assert!(!has_sel);
}
