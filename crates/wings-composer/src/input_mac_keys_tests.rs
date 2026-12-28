use gpui::{ClipboardItem, Focusable, Keystroke, Modifiers, TestAppContext};

use crate::draft::Draft;
use crate::edit_menu::{Copy, Cut, Paste, SelectAll};
use crate::input::ComposerInput;
use crate::input_keys::{
    KeyCommand as K, clear_kill_buffer, delete_with_kill, is_mac_kill_keystroke_for, killed_text,
    record_kill, resolve_key_command_for, transpose_chars,
};

fn ks(key: &str, modifiers: Modifiers) -> Keystroke {
    Keystroke {
        modifiers,
        key: key.to_owned(),
        key_char: None,
    }
}

#[test]
fn macos_ctrl_system_keys_and_non_macos_select_all_and_redo() {
    let ctrl = Modifiers::control();
    let cmd = Modifiers::command();
    let opt = Modifiers::alt();
    let shift = Modifiers::shift();
    let cmd_shift = Modifiers {
        platform: true,
        shift: true,
        ..Default::default()
    };

    for (key, expected) in [
        (
            "a",
            K::MoveHome {
                shift: false,
                doc: false,
            },
        ),
        (
            "e",
            K::MoveEnd {
                shift: false,
                doc: false,
            },
        ),
        (
            "b",
            K::MoveLeft {
                shift: false,
                word: false,
                line: false,
            },
        ),
        (
            "f",
            K::MoveRight {
                shift: false,
                word: false,
                line: false,
            },
        ),
        (
            "d",
            K::DeleteForward {
                word: false,
                line: false,
            },
        ),
        (
            "h",
            K::DeleteBackward {
                word: false,
                line: false,
            },
        ),
        (
            "k",
            K::DeleteForward {
                word: false,
                line: true,
            },
        ),
        (
            "u",
            K::DeleteBackward {
                word: false,
                line: true,
            },
        ),
        (
            "w",
            K::DeleteBackward {
                word: true,
                line: false,
            },
        ),
        ("t", K::TransposeChars),
        ("y", K::Yank),
    ] {
        assert_eq!(
            resolve_key_command_for(&ks(key, ctrl), true, true),
            Some(expected),
            "macOS Ctrl+{key}"
        );
    }

    // Linux/Windows: Ctrl+A selects all, Ctrl+Y redoes, macOS readline-style chords do not fire.
    assert_eq!(
        resolve_key_command_for(&ks("a", ctrl), true, false),
        Some(K::SelectAll)
    );
    assert_eq!(
        resolve_key_command_for(&ks("y", ctrl), true, false),
        Some(K::History { redo: true })
    );
    for key in ["b", "d", "e", "f", "h", "k", "t", "u"] {
        assert_eq!(resolve_key_command_for(&ks(key, ctrl), true, false), None);
    }

    // Cmd shortcuts on macOS.
    for (key, mods, expected) in [
        ("a", cmd, K::SelectAll),
        ("c", cmd, K::Copy),
        ("x", cmd, K::Cut),
        ("v", cmd, K::Paste),
        ("z", cmd, K::History { redo: false }),
        ("z", cmd_shift, K::History { redo: true }),
        (
            "left",
            cmd,
            K::MoveLeft {
                shift: false,
                word: false,
                line: true,
            },
        ),
        (
            "right",
            cmd,
            K::MoveRight {
                shift: false,
                word: false,
                line: true,
            },
        ),
        (
            "left",
            opt,
            K::MoveLeft {
                shift: false,
                word: true,
                line: false,
            },
        ),
        (
            "right",
            opt,
            K::MoveRight {
                shift: false,
                word: true,
                line: false,
            },
        ),
        (
            "backspace",
            opt,
            K::DeleteBackward {
                word: true,
                line: false,
            },
        ),
        (
            "backspace",
            cmd,
            K::DeleteBackward {
                word: false,
                line: true,
            },
        ),
        (
            "left",
            shift,
            K::MoveLeft {
                shift: true,
                word: false,
                line: false,
            },
        ),
        (
            "right",
            shift,
            K::MoveRight {
                shift: true,
                word: false,
                line: false,
            },
        ),
    ] {
        assert_eq!(
            resolve_key_command_for(&ks(key, mods), true, true),
            Some(expected),
            "macOS {key} {mods:?}"
        );
    }

    // Kill-chord predicate stays scoped to unmasked macOS Ctrl+K/U/W.
    for key in ["k", "u", "w"] {
        assert!(is_mac_kill_keystroke_for(&ks(key, ctrl), true, true));
        assert!(!is_mac_kill_keystroke_for(&ks(key, ctrl), false, true));
        assert!(!is_mac_kill_keystroke_for(&ks(key, ctrl), true, false));
    }
    assert!(!is_mac_kill_keystroke_for(&ks("d", ctrl), true, true));
    assert!(!is_mac_kill_keystroke_for(&ks("h", ctrl), true, true));
}

#[test]
fn transpose_chars_handles_middle_end_start_selection_and_graphemes() {
    let mut d = Draft::default();
    d.replace(0..0, "abcd", false, None, false);
    // Middle: "ab|cd" -> "acb|d"
    d.select(2, 2);
    assert!(transpose_chars(&mut d));
    assert_eq!(d.state.text, "acbd");
    assert_eq!(d.state.head, 3);
    // End of line: "acbd|" -> "acdb|"
    d.select(4, 4);
    assert!(transpose_chars(&mut d));
    assert_eq!(d.state.text, "acdb");
    assert_eq!(d.state.head, 4);
    // Start of line: no-op
    d.select(0, 0);
    assert!(!transpose_chars(&mut d));
    assert_eq!(d.state.text, "acdb");
    // Active selection: no-op
    d.select(0, 2);
    assert!(!transpose_chars(&mut d));
    // Identical adjacent graphemes advance caret without mutating
    d.replace(0..d.state.text.len(), "aa", false, None, false);
    d.select(1, 1);
    assert!(!transpose_chars(&mut d));
    assert_eq!(d.state.head, 2);
    // Combining grapheme cluster stays intact ("e\u{0301}" + "x")
    d.replace(0..d.state.text.len(), "e\u{0301}x", false, None, false);
    d.select("e\u{0301}".len(), "e\u{0301}".len());
    assert!(transpose_chars(&mut d));
    assert_eq!(d.state.text, "xe\u{0301}");
}

#[test]
fn kill_buffer_records_and_bounds_size_and_respects_save_flag() {
    clear_kill_buffer();
    let mut d = Draft::default();
    d.replace(0..0, "hello world", false, None, false);
    d.select(5, 5);
    assert!(delete_with_kill(&mut d, true, false, true, false, true));
    assert_eq!(d.state.text, "hello");
    assert_eq!(killed_text(), " world");
    // When save_kill is false (e.g. masked field or non-macOS), previous kill stays untouched.
    assert!(delete_with_kill(&mut d, false, true, false, false, false));
    assert_eq!(killed_text(), " world");
    // Oversized slices are rejected so the kill buffer remains bounded.
    let huge = "x".repeat(1024 * 1024 + 1);
    record_kill(&huge);
    assert_eq!(killed_text(), " world");
    clear_kill_buffer();
}

#[gpui::test]
fn composer_input_handles_edit_menu_actions_and_yank_transpose(cx: &mut TestAppContext) {
    clear_kill_buffer();
    let win = cx.add_window(|_, cx| ComposerInput::new("Search", true, cx));
    let mut vcx = gpui::VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |inp, w, cx| {
        w.activate_window();
        let focus = inp.focus_handle(cx);
        w.focus(&focus, cx);
        inp.set_text("agent mark", cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();

    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("agent mark")
    );
    vcx.dispatch_action(Cut);
    vcx.run_until_parked();
    assert_eq!(win.read_with(&vcx, |i, _| i.text().to_owned()).unwrap(), "");
    vcx.write_to_clipboard(ClipboardItem::new_string("ab".into()));
    vcx.dispatch_action(Paste);
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |i, _| i.text().to_owned()).unwrap(),
        "ab"
    );

    // Transpose and yank directly on ComposerInput.
    win.update(&mut vcx, |inp, w, cx| {
        inp.run_mac_transpose(w, cx);
        record_kill(" cd");
        inp.run_mac_yank(w, cx);
    })
    .unwrap();
    assert_eq!(
        win.read_with(&vcx, |i, _| i.text().to_owned()).unwrap(),
        "ba cd"
    );

    // Masked input ignores Copy/Cut menu actions and does not overwrite clipboard.
    vcx.write_to_clipboard(ClipboardItem::new_string("keep".into()));
    win.update(&mut vcx, |inp, _, cx| {
        inp.set_masked(true);
        inp.set_text("secret", cx);
        cx.notify();
    })
    .unwrap();
    vcx.run_until_parked();
    vcx.dispatch_action(SelectAll);
    vcx.dispatch_action(Copy);
    vcx.dispatch_action(Cut);
    vcx.run_until_parked();
    assert_eq!(
        win.read_with(&vcx, |i, _| i.text().to_owned()).unwrap(),
        "secret"
    );
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("keep")
    );
    clear_kill_buffer();
}
