//! Extended mounted GPUI regression tests for margin selection: `dragfocus`,
//! scroll position, live prepend rebase, right-click menu, edge auto-scroll,
//! scrollbar/Find-bar occlusion, and scrolled sticky-prompt pinning.

use gpui::{ClipboardItem, Focusable, Modifiers, MouseButton, TestAppContext, point, px};
use wings_protocol::{
    api::Connection,
    core::{Client, Phase},
};
use wings_transcript::model::MessageRole;
use wings_transcript::selection::SelectionLineage;

use super::super::tests::{msg, open_workspace, pump};
use super::{block, click_n, drag, open_sized, reset_top, selected};

#[gpui::test]
fn margin_drag_preserves_dragfocus_scroll_right_click_and_prepend(cx: &mut TestAppContext) {
    let text = "Read the tide carefully.";
    let (win, mut vcx) =
        open_workspace(cx, vec![msg("reply", MessageRole::Assistant, text)], false);
    let b = block(win, &vcx, text);
    let start = point(b.left() - px(3.0), b.center().y);
    let end = point(b.left() + px(80.0), b.center().y);
    let focus_key = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    let m = Modifiers::default();

    // Stationary pointer 3px left of text immediately after keyboard focus to composer.
    vcx.simulate_mouse_move(start, None, m);
    vcx.simulate_keystrokes(focus_key);
    vcx.simulate_keystrokes("escape");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.composer_input.focus_handle(cx).is_focused(w));
        assert_eq!(w.mouse_position(), start);
    })
    .unwrap();
    let offset_before = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset())
        .unwrap();
    vcx.simulate_mouse_down(start, MouseButton::Left, m);
    vcx.simulate_mouse_move(end, Some(MouseButton::Left), m);
    vcx.simulate_mouse_up(end, MouseButton::Left, m);
    vcx.run_until_parked();
    vcx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("untouched".into())));
    vcx.dispatch_action(crate::bootstrap::Copy);
    let copied = vcx.read(|app| app.read_from_clipboard().unwrap().text().unwrap());
    assert!(
        copied.starts_with("Read"),
        "expected margin first-drag copy after {focus_key}+escape, got {copied:?}"
    );
    let offset_after = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.offset())
        .unwrap();
    assert_eq!(
        offset_before, offset_after,
        "margin drag moved scroll offset"
    );

    // Prepending older messages in a live session preserves the selection started in the margin.
    let lineage = {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut c = Client::new(tx);
        c.connect(Connection {
            url: "http://127.0.0.1".into(),
            ..Default::default()
        });
        c.phase = Phase::Online;
        c.chat.stored = "pier".into();
        c.chat.id = "live".into();
        let scope = c.timeline_scope(c.tabs[0].view_id).unwrap();
        SelectionLineage::Live {
            owner: (1, 1),
            scope,
        }
    };
    win.update(&mut vcx, |ws, _, _| {
        let tr = &mut ws.workspace.transcript;
        tr.selection
            .reconcile_messages(&tr.messages, lineage.clone());
        tr.messages
            .splice(..0, [msg("old0", MessageRole::Assistant, "Earlier turn.")]);
        tr.selection.reconcile_messages(&tr.messages, lineage);
        assert_eq!(tr.selection.selected_text(&tr.messages), copied);
    })
    .unwrap();
    win.update(&mut vcx, |_, _, cx| cx.notify()).unwrap();
    pump(&mut vcx);

    // Right-click opens context menu; left-click in margin dismisses it.
    let rb = block(win, &vcx, text);
    vcx.simulate_mouse_move(point(rb.left() + px(12.0), rb.center().y), None, m);
    vcx.simulate_mouse_down(
        point(rb.left() + px(12.0), rb.center().y),
        MouseButton::Right,
        m,
    );
    vcx.simulate_mouse_up(
        point(rb.left() + px(12.0), rb.center().y),
        MouseButton::Right,
        m,
    );
    vcx.run_until_parked();
    assert!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_context_menu())
            .unwrap()
    );
    click_n(&mut vcx, point(rb.left() - px(3.0), rb.center().y), 1, m);
    assert!(
        !win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_context_menu())
            .unwrap()
    );
}

#[gpui::test]
fn margin_drag_supports_edge_scroll_and_preserves_scrollbar_and_links(cx: &mut TestAppContext) {
    let mut msgs = Vec::new();
    for i in 0..18 {
        msgs.push(msg(
            &format!("m{i}"),
            if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            &format!("Line {i} alpha beta gamma delta [docs](https://example.com/docs) end."),
        ));
    }
    let (win, mut vcx) = open_sized(cx, 900.0, 520.0, msgs);
    reset_top(win, &mut vcx);

    let first_reply = block(win, &vcx, "Line 1 alpha");
    let vp = win
        .read_with(&vcx, |ws, _| ws.transcript_scroll.bounds())
        .unwrap();
    let m = Modifiers::default();

    // Drag from left margin to bottom edge of viewport arms edge auto-scroll.
    let start = point(first_reply.left() - px(3.0), first_reply.center().y);
    let edge = point(first_reply.left() + px(40.0), vp.bottom() - px(2.0));
    vcx.simulate_mouse_move(start, None, m);
    vcx.simulate_mouse_down(start, MouseButton::Left, m);
    vcx.simulate_mouse_move(edge, Some(MouseButton::Left), m);
    let (dragging, auto_scrolling) = win
        .read_with(&vcx, |ws, _| {
            let s = &ws.workspace.transcript.selection;
            (s.is_dragging(), s.debug_is_auto_scrolling())
        })
        .unwrap();
    assert!(
        dragging && auto_scrolling,
        "margin drag must arm edge scroll"
    );
    vcx.simulate_mouse_up(edge, MouseButton::Left, m);
    vcx.run_until_parked();

    // Drag starting on the overlay scrollbar thumb/lane must not start selection.
    reset_top(win, &mut vcx);
    let sb = vcx
        .debug_bounds("portal-transcript-scrollbar")
        .expect("overlay scrollbar visible on tall transcript");
    drag(
        &mut vcx,
        sb.center(),
        point(first_reply.left() + px(40.0), sb.center().y + px(40.0)),
    );
    assert!(!selected(win, &vcx).0, "scrollbar drag must not select");

    // Plain click on a link does not leave a selection.
    reset_top(win, &mut vcx);
    click_n(
        &mut vcx,
        point(first_reply.left() + px(210.0), first_reply.center().y),
        1,
        m,
    );
    assert!(!selected(win, &vcx).0);

    // Find bar (.occlude()) over the column blocks margin drag behind it.
    reset_top(win, &mut vcx);
    let find_key = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    vcx.simulate_keystrokes(find_key);
    vcx.run_until_parked();
    if let Some(fb) = vcx.debug_bounds("transcript-find-bar") {
        drag(
            &mut vcx,
            point(fb.left() + px(4.0), fb.center().y),
            point(fb.left() + px(40.0), fb.center().y),
        );
        assert!(
            !selected(win, &vcx).0,
            "find bar drag must not select behind it"
        );
    }
}

#[gpui::test]
fn scrolled_sticky_prompt_margin_drag_selects_pinned_not_covered_reply(cx: &mut TestAppContext) {
    let body = (0..24)
        .map(|i| format!("Covered reply paragraph {i} with long filler text across the column."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let msgs = vec![
        msg("u_pin", MessageRole::User, "Pinned prompt anchor"),
        msg("a_long", MessageRole::Assistant, &body),
    ];
    let (win, mut vcx) = open_sized(cx, 1200.0, 600.0, msgs);
    reset_top(win, &mut vcx);
    // Scroll down so early paragraphs of `a_long` sit underneath the pinned sticky band.
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-180.0)));
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);

    let pinned = block(win, &vcx, "Pinned prompt anchor");
    let visible_reply = block(win, &vcx, "Covered reply paragraph 6");
    // Dragging solely inside the blank left side of the sticky band selects nothing behind it.
    drag(
        &mut vcx,
        point(visible_reply.left() + px(2.0), pinned.center().y),
        point(visible_reply.left() + px(140.0), pinned.center().y),
    );
    assert!(
        !selected(win, &vcx).0,
        "sticky band blank drag must not select covered reply, got {:?}",
        selected(win, &vcx).1
    );

    // Dragging from the blank left side into the pinned prompt bubble selects the pinned prompt.
    drag(
        &mut vcx,
        point(visible_reply.left() + px(16.0), pinned.center().y),
        point(pinned.left() + px(50.0), pinned.center().y),
    );
    let (has, text) = selected(win, &vcx);
    assert!(has, "expected selection from sticky prompt left margin");
    assert!(
        text.starts_with("Pinned") && !text.contains("Covered"),
        "sticky band drag must select pinned prompt, not covered reply; got {text:?}"
    );
}

#[gpui::test]
fn late_mounted_reveal_action_strip_does_not_start_margin_selection(cx: &mut TestAppContext) {
    let msgs = vec![
        msg("u1", MessageRole::User, "Please summarize"),
        msg("a1", MessageRole::Assistant, "Copyable assistant reply"),
        msg("u2", MessageRole::User, "Second prompt"),
        msg("a2", MessageRole::Assistant, "Latest reply"),
    ];
    let (win, mut vcx) = open_sized(cx, 1200.0, 900.0, msgs);
    reset_top(win, &mut vcx);
    // Hover the first finished assistant row so `RevealBar` mounts its action strip late.
    let reply = block(win, &vcx, "Copyable assistant reply");
    let before = wings_ui::work::so_far().bars_built;
    vcx.simulate_mouse_move(reply.center(), None, Modifiers::default());
    vcx.run_until_parked();
    assert!(
        wings_ui::work::so_far().bars_built > before,
        "expected RevealBar to mount on hover"
    );
    let copy = vcx
        .debug_bounds("focus-target-msg-1-a1-copy")
        .expect("mounted assistant copy button");
    vcx.simulate_mouse_move(copy.center(), None, Modifiers::default());
    vcx.run_until_parked();
    drag(
        &mut vcx,
        copy.center(),
        point(copy.center().x + px(40.0), copy.center().y),
    );
    assert!(
        !selected(win, &vcx).0,
        "dragging from late-mounted action button must not start margin selection"
    );
    vcx.simulate_mouse_move(reply.center(), None, Modifiers::default());
    vcx.run_until_parked();
    let copy = vcx
        .debug_bounds("focus-target-msg-1-a1-copy")
        .expect("mounted assistant copy button after re-hover");
    vcx.simulate_mouse_move(copy.center(), None, Modifiers::default());
    vcx.run_until_parked();
    vcx.update(|_, app| app.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
    vcx.simulate_click(copy.center(), Modifiers::default());
    vcx.run_until_parked();
    assert!(
        !selected(win, &vcx).0,
        "clicking late-mounted action button must leave selection empty"
    );
    let copied = vcx
        .update(|_, app| app.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert_eq!(copied, "Copyable assistant reply");
}
