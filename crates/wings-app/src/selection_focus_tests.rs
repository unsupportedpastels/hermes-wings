//! A focus notification follows prepaint. The first press has no hover to repair its hit map.
use super::tests::{msg, open_workspace};
use gpui::{ClipboardItem, Focusable, Modifiers, MouseButton::Left, TestAppContext, point, px};
use wings_transcript::model::MessageRole;

#[gpui::test]
fn first_drag_immediately_after_keyboard_focus(cx: &mut TestAppContext) {
    let text = "Read the tide";
    let (win, mut v) = open_workspace(cx, vec![msg("reply", MessageRole::Assistant, text)], false);
    let focus = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    let m = Modifiers::default();
    for key in [focus, "enter"] {
        let b = win
            .read_with(&v, |ws, _| {
                ws.workspace
                    .transcript
                    .selection
                    .debug_block_bounds()
                    .into_iter()
                    .find(|(_, s, _)| s == text)
                    .unwrap()
                    .2
            })
            .unwrap();
        let start = point(b.left() + px(1.), b.center().y);
        let end = point(b.right() + px(2.), start.y);
        v.simulate_mouse_move(start, None, m);
        // Enter exercises the return from the preceding drag, rather than an empty selection.
        v.simulate_keystrokes(key);
        win.update(&mut v, |ws, w, c| {
            assert!(ws.composer_input.focus_handle(c).is_focused(w));
            assert!(!ws.workspace.transcript.selection.has_selection());
            assert_eq!(w.mouse_position(), start);
        })
        .unwrap();
        v.simulate_mouse_down(start, Left, m);
        v.simulate_mouse_move(end, Some(Left), m);
        v.simulate_mouse_up(end, Left, m);
        v.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("untouched".into())));
        v.dispatch_action(crate::bootstrap::Copy);
        assert_eq!(
            v.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
            text,
            "{key}"
        );
    }
}

#[gpui::test]
fn composer_gain_still_cancels_a_pending_transcript_press(cx: &mut TestAppContext) {
    let (win, mut v) = open_workspace(
        cx,
        vec![msg("reply", MessageRole::Assistant, "Read the tide")],
        false,
    );
    let b = win
        .read_with(&v, |ws, _| {
            ws.workspace.transcript.selection.debug_block_bounds()[0].2
        })
        .unwrap();
    let start = point(b.left() + px(1.), b.center().y);
    let m = Modifiers::default();
    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, Left, m);
    win.update(&mut v, |ws, w, c| {
        // A focus request without a window has only set the model flag.
        ws.focus_composer_opt(None, c);
        assert!(!ws.workspace.transcript.selection.has_selection());
        w.focus(&ws.composer_input.focus_handle(c), c);
    })
    .unwrap();
    v.simulate_mouse_move(b.center(), Some(Left), m);
    win.update(&mut v, |ws, w, c| {
        assert!(ws.composer_input.focus_handle(c).is_focused(w));
        let selection = &ws.workspace.transcript.selection;
        assert!(!selection.is_dragging());
        assert!(!selection.has_selection());
    })
    .unwrap();
    v.simulate_mouse_up(b.center(), Left, m);
}

#[gpui::test]
fn escape_when_empty_preserves_hit_targets_and_dismisses_active_state(cx: &mut TestAppContext) {
    let text = "Read the tide";
    let (win, mut v) = open_workspace(cx, vec![msg("reply", MessageRole::Assistant, text)], false);
    let focus = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    let b = win
        .read_with(&v, |ws, _| {
            ws.workspace
                .transcript
                .selection
                .debug_block_bounds()
                .into_iter()
                .find(|(_, s, _)| s == text)
                .unwrap()
                .2
        })
        .unwrap();
    let start = point(b.left() + px(1.), b.center().y);
    let end = point(b.right() + px(2.), start.y);
    let m = Modifiers::default();

    // Empty Escape after Ctrl/Cmd+L keeps the painted hit map and still returns false.
    v.simulate_mouse_move(start, None, m);
    v.simulate_keystrokes(focus);
    v.simulate_keystrokes("escape");
    win.update(&mut v, |ws, w, c| {
        assert!(ws.composer_input.focus_handle(c).is_focused(w));
        let sel = &ws.workspace.transcript.selection;
        assert!(sel.has_prepainted_frame());
        assert!(!sel.debug_block_bounds().is_empty());
        assert!(!super::dismiss(ws));
        assert!(sel.has_prepainted_frame());
        assert_eq!(w.mouse_position(), start);
    })
    .unwrap();
    v.simulate_mouse_down(start, Left, m);
    v.simulate_mouse_move(end, Some(Left), m);
    v.simulate_mouse_up(end, Left, m);
    v.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("untouched".into())));
    v.dispatch_action(crate::bootstrap::Copy);
    assert_eq!(
        v.read(|app| app.read_from_clipboard().unwrap().text().unwrap()),
        text
    );

    // With nothing selected, Escape still falls through to close the Find bar.
    v.simulate_keystrokes(focus);
    win.update(&mut v, |ws, w, c| {
        crate::workspace::find_glue::open_or_refocus(ws, w, c);
    })
    .unwrap();
    v.run_until_parked();
    assert!(
        win.read_with(&v, |ws, _| ws.workspace.transcript.find.open)
            .unwrap()
    );
    v.simulate_keystrokes("escape");
    v.run_until_parked();
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.find.open);
        assert!(ws.workspace.transcript.selection.has_prepainted_frame());
    })
    .unwrap();

    // Pending press, active drag, context menu, and selection still dismiss with true.
    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, Left, m);
    win.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.selection.has_selection());
        assert!(super::dismiss(ws));
        assert_eq!(ws.workspace.transcript.selection, Default::default());
    })
    .unwrap();
    v.simulate_mouse_move(end, Some(Left), m);
    assert!(
        !win.read_with(&v, |ws, _| ws.workspace.transcript.selection.is_dragging())
            .unwrap()
    );
    v.simulate_mouse_up(end, Left, m);
    super::tests::pump(&mut v);

    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, Left, m);
    v.simulate_mouse_move(end, Some(Left), m);
    win.read_with(&v, |ws, _| {
        assert!(ws.workspace.transcript.selection.is_dragging());
        assert!(super::dismiss(ws));
        assert!(!ws.workspace.transcript.selection.is_dragging());
        assert!(!ws.workspace.transcript.selection.has_selection());
    })
    .unwrap();
    v.simulate_mouse_up(end, Left, m);
    super::tests::pump(&mut v);

    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, Left, m);
    v.simulate_mouse_move(end, Some(Left), m);
    v.simulate_mouse_up(end, Left, m);
    v.simulate_mouse_move(start, None, m);
    v.simulate_mouse_down(start, gpui::MouseButton::Right, m);
    v.simulate_mouse_up(start, gpui::MouseButton::Right, m);
    win.read_with(&v, |ws, _| {
        let sel = &ws.workspace.transcript.selection;
        assert!(sel.has_context_menu());
        assert!(super::dismiss(ws));
        assert!(!sel.has_context_menu());
        assert!(sel.has_selection());
        assert!(super::dismiss(ws));
        assert!(!sel.has_selection());
        assert!(!super::dismiss(ws));
    })
    .unwrap();
}
