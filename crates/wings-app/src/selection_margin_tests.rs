//! Mounted GPUI regression tests for starting transcript text selection in
//! empty space inside the transcript column while keeping outside gutters,
//! controls, focus, scroll position, right-click, and prepend rebase intact.

use gpui::{
    Bounds, Focusable, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point,
    TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use wings_transcript::model::{
    MessageAttachment, MessageRole, ToolCallItem, ToolCallStatus, TranscriptAction,
    TranscriptMessage,
};

use super::tests::{msg, pump};
use crate::fixture_loader::LoadedWorkspace;
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

#[path = "selection_margin_extra_tests.rs"]
mod extra;

fn open_sized(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
    messages: Vec<TranscriptMessage>,
) -> (WindowHandle<WingsWorkspace>, VisualTestContext) {
    install_test_guards();
    cx.update(|cx| register_globals(cx, RuntimeOptions::default(), None));
    let win = cx.open_window(size(px(width), px(height)), |_, cx| {
        let mut loaded = LoadedWorkspace::empty(Some("fixture".into()));
        loaded.create_new_chat(None);
        loaded.transcript.messages = messages.into();
        WingsWorkspace::from_loaded(
            loaded,
            ConnectionMode::Fixture,
            RuntimeOptions::default(),
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut vcx, |ws, w, cx| {
        w.activate_window();
        w.focus(&ws.focus.clone(), cx);
        ws.workspace.composer.focused = false;
        ws.shell.sidebar_open = false;
        cx.notify();
    })
    .unwrap();
    pump(&mut vcx);
    (win, vcx)
}

fn click_n(vcx: &mut VisualTestContext, pos: Point<Pixels>, count: usize, modifiers: Modifiers) {
    vcx.simulate_mouse_move(pos, None, modifiers);
    for c in 1..=count {
        vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers,
            click_count: c,
            first_mouse: false,
        });
        vcx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers,
            click_count: c,
        });
    }
    vcx.run_until_parked();
}

fn drag(vcx: &mut VisualTestContext, a: Point<Pixels>, b: Point<Pixels>) {
    let m = Modifiers::default();
    vcx.simulate_mouse_move(a, None, m);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: a,
        modifiers: m,
        click_count: 1,
        first_mouse: false,
    });
    let mid = point((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
    vcx.simulate_mouse_move(mid, Some(MouseButton::Left), m);
    vcx.simulate_mouse_move(b, Some(MouseButton::Left), m);
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: b,
        modifiers: m,
        click_count: 1,
    });
    vcx.run_until_parked();
}

fn sample_messages() -> Vec<TranscriptMessage> {
    let u1 = msg("u1", MessageRole::User, "User prompt hello world");
    let mut a1 = msg(
        "a1",
        MessageRole::Assistant,
        "First alpha paragraph line.\n\nSecond beta paragraph line.\n\n```\nconst value = 42;\nreturn value;\n```\n\n- Bullet gamma item\n- Bullet delta item\n\nAfter tool epsilon line.",
    );
    a1.work_open = true;
    a1.tool_calls.push(ToolCallItem {
        id: "tc1".into(),
        tool_call_id: "tc1".into(),
        name: "read_file".into(),
        title: "Read notes.md".into(),
        status: ToolCallStatus::Done,
        stdout: Some("file body".into()),
        work_open: true,
        ..Default::default()
    });
    let u2 = msg("u2", MessageRole::User, "Second prompt for timeline");
    let a2 = msg("a2", MessageRole::Assistant, "Next message zeta line.");
    vec![u1, a1, u2, a2]
}

fn reset_top(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        ws.handle_transcript_action(TranscriptAction::CancelEdit, cx);
        ws.workspace.transcript.selection.clear();
        ws.workspace.composer.focused = false;
        w.focus(&ws.focus.clone(), cx);
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        if let Some(tc) = ws
            .workspace
            .transcript
            .messages
            .get_mut(1)
            .and_then(|m| m.tool_calls.first_mut())
        {
            tc.expanded = false;
        }
        cx.notify();
    })
    .unwrap();
    pump(vcx);
}

fn block(
    win: WindowHandle<WingsWorkspace>,
    vcx: &VisualTestContext,
    needle: &str,
) -> Bounds<Pixels> {
    win.read_with(vcx, |ws, _| {
        ws.workspace
            .transcript
            .selection
            .debug_block_bounds()
            .into_iter()
            .find(|(_, t, _)| t.contains(needle))
            .unwrap_or_else(|| panic!("missing block {needle}"))
            .2
    })
    .unwrap()
}

fn selected(win: WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> (bool, String) {
    win.read_with(vcx, |ws, _| {
        let s = &ws.workspace.transcript.selection;
        (
            s.has_selection(),
            s.selected_text(&ws.workspace.transcript.messages),
        )
    })
    .unwrap()
}

fn focus_composer(win: WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| {
        ws.workspace.composer.focused = true;
        w.focus(&ws.composer_input.focus_handle(cx), cx);
        cx.notify();
    })
    .unwrap();
    pump(vcx);
}

#[gpui::test]
fn margin_drag_selects_in_column_empty_space(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_sized(cx, 1400.0, 900.0, sample_messages());
    reset_top(win, &mut vcx);

    let u1 = block(win, &vcx, "User prompt");
    let p1 = block(win, &vcx, "First alpha");
    let p2 = block(win, &vcx, "Second beta");
    let c1 = block(win, &vcx, "const value");
    let c2 = block(win, &vcx, "return value");
    let li1 = block(win, &vcx, "Bullet gamma");
    let p3 = block(win, &vcx, "After tool");
    let u2 = block(win, &vcx, "Second prompt");
    let p4 = block(win, &vcx, "Next message");
    let code_body = vcx.debug_bounds("transcript-code-body").unwrap();
    let user_bubble = vcx.debug_bounds("transcript-user-message").unwrap();
    let tool_title = vcx.debug_bounds("transcript-tool-title").unwrap();

    let cases: &[(&str, Point<Pixels>, Point<Pixels>, &str)] = &[
        (
            "left_3px",
            point(p1.left() - px(3.0), p1.center().y),
            point(p1.left() + px(80.0), p1.center().y),
            "First",
        ),
        (
            "left_15px_inset",
            point(p1.left() - px(15.0), p1.center().y),
            point(p1.left() + px(80.0), p1.center().y),
            "First",
        ),
        (
            "right_10px_inset",
            point(p1.right() + px(10.0), p1.center().y),
            point(p1.left() + px(40.0), p1.center().y),
            "paragraph line.",
        ),
        (
            "between_paragraphs_down",
            point(p1.left() + px(20.0), (p1.bottom() + p2.top()) * 0.5),
            point(p2.left() + px(80.0), p2.center().y),
            "Second",
        ),
        (
            "between_paragraphs_up",
            point(p1.left() + px(20.0), (p1.bottom() + p2.top()) * 0.5),
            point(p1.left() + px(40.0), p1.center().y),
            "paragraph line.",
        ),
        (
            "between_u1_and_a1",
            point(
                p1.left() + px(20.0),
                (user_bubble.bottom() + p1.top()) * 0.5,
            ),
            point(p1.left() + px(80.0), p1.center().y),
            "First",
        ),
        (
            "between_msgs_gap",
            point(p1.left() + px(20.0), (u2.bottom() + p4.top()) * 0.5),
            point(p4.left() + px(80.0), p4.center().y),
            "Next",
        ),
        (
            "code_pad_left",
            point(code_body.left() + px(4.0), c1.center().y),
            point(c1.left() + px(60.0), c1.center().y),
            "const",
        ),
        (
            "code_pad_top",
            point(c1.left() + px(20.0), code_body.top() + px(3.0)),
            point(c1.left() + px(60.0), c1.center().y),
            "const",
        ),
        (
            "code_pad_right",
            point(code_body.right() - px(80.0), c1.center().y),
            point(c1.left() + px(20.0), c1.center().y),
            "value = 42;",
        ),
        (
            "code_pad_right_edge",
            point(code_body.right() - px(4.0), c2.center().y),
            point(c2.left() + px(20.0), c2.center().y),
            "value;",
        ),
        (
            "left_of_bullet_inside",
            point(p1.left() + px(4.0), li1.center().y),
            point(li1.left() + px(60.0), li1.center().y),
            "Bullet",
        ),
        (
            "left_of_bullet_3px_out",
            point(p1.left() - px(3.0), li1.center().y),
            point(li1.left() + px(60.0), li1.center().y),
            "Bullet",
        ),
        (
            "beside_user_left_col",
            point(p1.left() + px(20.0), u1.center().y),
            point(u1.left() + px(60.0), u1.center().y),
            "User",
        ),
        (
            "beside_user_pad_left",
            point(p1.left() - px(10.0), u1.center().y),
            point(u1.left() + px(60.0), u1.center().y),
            "User",
        ),
        (
            "beside_user_right_pad",
            point(user_bubble.right() + px(4.0), u1.center().y),
            point(u1.left() + px(60.0), u1.center().y),
            "world",
        ),
        (
            "tool_row_right_of_fit",
            point(tool_title.right() + px(200.0), tool_title.center().y),
            point(p3.left() + px(60.0), p3.center().y),
            "epsilon line.",
        ),
    ];

    for &(name, a, b, want) in cases {
        reset_top(win, &mut vcx);
        drag(&mut vcx, a, b);
        let (has, text) = selected(win, &vcx);
        assert!(has, "{name}: expected selection, got empty");
        assert!(
            text.contains(want),
            "{name}: expected selection containing {want:?}, got {text:?}"
        );
        if name == "between_paragraphs_down" {
            assert!(
                !text.starts_with('\n'),
                "{name}: unexpected leading newline in {text:?}"
            );
        }
        if name == "tool_row_right_of_fit" {
            let expanded = win
                .read_with(&vcx, |ws, _| {
                    ws.workspace.transcript.messages[1].tool_calls[0].expanded
                })
                .unwrap();
            assert!(!expanded, "{name}: tool row must not toggle on margin drag");
        }
        // User drag must not trigger prompt edit mode.
        let editing = win
            .read_with(&vcx, |ws, _| {
                ws.workspace.transcript.prompt_ui.editing.is_some()
            })
            .unwrap();
        assert!(!editing, "{name}: drag must not open prompt editor");
    }

    // Control: dragging directly on user text also works cleanly without opening edit.
    reset_top(win, &mut vcx);
    drag(
        &mut vcx,
        point(u1.left() + px(2.0), u1.center().y),
        point(u1.left() + px(80.0), u1.center().y),
    );
    let (has, text) = selected(win, &vcx);
    assert!(has && text.contains("User"), "ctrl u1 drag got {text:?}");
}

#[gpui::test]
fn margin_clicks_clear_and_support_shift_double_triple(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_sized(cx, 1400.0, 900.0, sample_messages());
    reset_top(win, &mut vcx);
    let p1 = block(win, &vcx, "First alpha");
    let p2 = block(win, &vcx, "Second beta");
    let left_margin = point(p1.left() - px(3.0), p1.center().y);
    let para_gap = point(p1.left() + px(20.0), (p1.bottom() + p2.top()) * 0.5);
    let outer_gutter = point(p1.left() - px(40.0), p1.center().y);

    // Plain click in any empty space clears an active selection without starting one.
    for (name, pos) in [
        ("left_margin", left_margin),
        ("para_gap", para_gap),
        ("outer_gutter", outer_gutter),
    ] {
        reset_top(win, &mut vcx);
        drag(
            &mut vcx,
            point(p1.left() + px(35.0), p1.center().y),
            point(p1.left() + px(70.0), p1.center().y),
        );
        assert!(selected(win, &vcx).0, "{name}: failed to seed selection");
        click_n(&mut vcx, pos, 1, Modifiers::default());
        assert!(
            !selected(win, &vcx).0,
            "{name}: plain click must clear selection"
        );
    }

    // Shift-click in left margin extends from a collapsed anchor on p1.
    reset_top(win, &mut vcx);
    click_n(
        &mut vcx,
        point(p1.left() + px(40.0), p1.center().y),
        1,
        Modifiers::default(),
    );
    click_n(&mut vcx, left_margin, 1, Modifiers::shift());
    let (has, text) = selected(win, &vcx);
    assert!(has && text.starts_with("First"), "shift-click got {text:?}");

    // Double-click and triple-click in left margin select word/block without hearting.
    reset_top(win, &mut vcx);
    click_n(&mut vcx, left_margin, 2, Modifiers::default());
    assert_eq!(selected(win, &vcx).1, "First");
    let hearts = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.transcript.messages[1].reactions.chips.len()
        })
        .unwrap();
    assert_eq!(hearts, 0, "double-click in margin must not heart reply");
    reset_top(win, &mut vcx);
    click_n(&mut vcx, left_margin, 3, Modifiers::default());
    assert_eq!(selected(win, &vcx).1, "First alpha paragraph line.");

    // Exact midpoint between paragraphs snaps to the lower paragraph on double/triple click.
    reset_top(win, &mut vcx);
    click_n(&mut vcx, para_gap, 2, Modifiers::default());
    assert_eq!(selected(win, &vcx).1, "Second");
    reset_top(win, &mut vcx);
    click_n(&mut vcx, para_gap, 3, Modifiers::default());
    assert_eq!(selected(win, &vcx).1, "Second beta paragraph line.");
}

#[gpui::test]
fn outside_column_and_controls_do_not_start_margin_selection(cx: &mut TestAppContext) {
    let (win, mut vcx) = open_sized(cx, 1400.0, 900.0, sample_messages());
    reset_top(win, &mut vcx);
    let u1 = block(win, &vcx, "User prompt");
    let p1 = block(win, &vcx, "First alpha");
    let p4 = block(win, &vcx, "Next message");
    let tool_title = vcx.debug_bounds("transcript-tool-title").unwrap();
    let composer = vcx.debug_bounds("composer-rich-input").unwrap();
    let user_bubble = vcx.debug_bounds("transcript-user-message").unwrap();

    // Outside column: outer viewport gutter, below column bottom, sidebar, top drag strip.
    let outside: &[(&str, Point<Pixels>, Point<Pixels>)] = &[
        (
            "outer_gutter_p1",
            point(p1.left() - px(40.0), p1.center().y),
            point(p1.left() + px(80.0), p1.center().y),
        ),
        (
            "outer_gutter_u1",
            point(p1.left() - px(40.0), u1.center().y),
            point(u1.left() + px(60.0), u1.center().y),
        ),
        (
            "below_last_message",
            point(p4.left() + px(20.0), p4.bottom() + px(90.0)),
            point(p4.left() + px(60.0), p4.center().y),
        ),
        (
            "sidebar_area",
            point(px(40.0), px(200.0)),
            point(p1.left() + px(40.0), px(200.0)),
        ),
        // On macOS, clicking x >= MAC_SAFE_LEFT (77.0) inside the top tab-bar drag region invokes
        // `TestWindow::start_window_move()` (`unimplemented!()` in gpui 0.3.0).
        #[cfg(not(target_os = "macos"))]
        (
            "top_drag_strip",
            point(px(500.0), px(12.0)),
            point(px(560.0), px(12.0)),
        ),
    ];
    for &(name, a, b) in outside {
        reset_top(win, &mut vcx);
        drag(&mut vcx, a, b);
        assert!(
            !selected(win, &vcx).0,
            "{name}: must not start selection, got {:?}",
            selected(win, &vcx).1
        );
        let empty = win
            .read_with(&vcx, |ws, _| {
                ws.workspace.transcript.selection == Default::default()
                    && !ws.workspace.transcript.selection.is_dragging()
            })
            .unwrap();
        assert!(empty, "{name}: must not plant a selection anchor");
    }

    // Composer drag does not start transcript selection and keeps composer focused.
    reset_top(win, &mut vcx);
    focus_composer(win, &mut vcx);
    drag(
        &mut vcx,
        point(composer.left() + px(10.0), composer.center().y),
        point(composer.left() + px(80.0), composer.center().y),
    );
    assert!(!selected(win, &vcx).0);
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.focused)
            .unwrap()
    );

    // Tool row toggle button: drag does not select; rapid double-click toggles open and closed.
    let tool_open = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| {
            ws.workspace.transcript.messages[1].tool_calls[0].expanded
        })
        .unwrap()
    };
    reset_top(win, &mut vcx);
    drag(
        &mut vcx,
        tool_title.center(),
        point(tool_title.center().x + px(40.0), p1.center().y),
    );
    assert!(!selected(win, &vcx).0, "tool toggle drag must not select");
    reset_top(win, &mut vcx);
    click_n(&mut vcx, tool_title.center(), 1, Modifiers::default());
    assert!(tool_open(&vcx), "single click expands tool row");
    click_n(&mut vcx, tool_title.center(), 2, Modifiers::default());
    assert!(
        !selected(win, &vcx).0,
        "rapid tool double-click must not select"
    );
    assert!(tool_open(&vcx), "rapid double-click fires both toggles");

    // User bubble plain click still opens prompt editor, and dragging in editor padding keeps it.
    reset_top(win, &mut vcx);
    click_n(
        &mut vcx,
        point(user_bubble.left() + px(4.0), user_bubble.center().y),
        1,
        Modifiers::default(),
    );
    let editor = vcx
        .debug_bounds("aui_edit-composer-root")
        .expect("prompt editor opened");
    drag(
        &mut vcx,
        point(editor.left() + px(3.0), editor.center().y),
        point(editor.left() + px(40.0), editor.center().y),
    );
    assert!(
        !selected(win, &vcx).0,
        "editor drag must not select transcript"
    );
    assert!(
        win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .prompt_ui
            .editing
            .is_some())
            .unwrap()
    );
}

#[gpui::test]
fn folded_work_image_and_narrow_timeline_do_not_start_selection(cx: &mut TestAppContext) {
    let u1 = msg("u1", MessageRole::User, "Run two steps");
    let mut step = msg("s1", MessageRole::Assistant, "Intermediate note");
    step.tool_calls.push(ToolCallItem {
        id: "t1".into(),
        tool_call_id: "t1".into(),
        name: "read_file".into(),
        title: "Read a.rs".into(),
        status: ToolCallStatus::Done,
        ..Default::default()
    });
    // Also test a standalone image paragraph and an attachment chip.
    let mut final_msg = msg(
        "a1",
        MessageRole::Assistant,
        "Final answer line.\n\n![shot](https://example.com/shot.png)",
    );
    final_msg.attachments.push(MessageAttachment {
        id: "att1".into(),
        label: "diagram.png".into(),
        badge: Some("PNG".into()),
        is_image: true,
    });
    let u2 = msg("u2", MessageRole::User, "Second prompt for narrow timeline");
    let a2 = msg("a2", MessageRole::Assistant, "Closing paragraph line.");

    // Narrow 760px window so the column overlaps the right-edge timeline rail.
    let (win, mut vcx) = open_sized(cx, 760.0, 640.0, vec![u1, step, final_msg, u2, a2]);
    reset_top(win, &mut vcx);

    let a1_bounds = block(win, &vcx, "Final answer");
    // Timeline rail drag must not select even when overlapping the transcript column.
    let tl = vcx
        .debug_bounds("thread-timeline")
        .expect("timeline visible");
    drag(
        &mut vcx,
        tl.center(),
        point(a1_bounds.left() + px(20.0), a1_bounds.center().y),
    );
    assert!(!selected(win, &vcx).0, "timeline drag must not select");

    // Attachment chip / image drag must not select.
    let att = vcx
        .debug_bounds("transcript-attachments")
        .expect("attachments strip");
    drag(
        &mut vcx,
        point(att.left() + px(12.0), att.center().y),
        point(att.left() + px(120.0), a1_bounds.center().y),
    );
    assert!(!selected(win, &vcx).0, "attachment drag must not select");

    // Inline image chip drag must not select.
    let img = vcx
        .debug_bounds("transcript-inline-image-chip")
        .expect("inline image chip");
    drag(
        &mut vcx,
        img.center(),
        point(img.center().x + px(60.0), img.center().y),
    );
    assert!(
        !selected(win, &vcx).0,
        "inline image chip drag must not select"
    );

    // Folded `Worked` summary row: drag on button does not select; rapid double-click toggles.
    let work = vcx
        .debug_bounds("turn-work-summary-1-a1")
        .or_else(|| vcx.debug_bounds("turn-work-summary-1-s1"))
        .expect("worked fold summary row");
    drag(
        &mut vcx,
        work.center(),
        point(work.center().x + px(50.0), a1_bounds.center().y),
    );
    assert!(!selected(win, &vcx).0, "worked fold drag must not select");
}
