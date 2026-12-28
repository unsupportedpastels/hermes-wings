use super::super::{
    STAGE_PILL_CLEARANCE_PX, stage_pill_offset_is_scrolled, stage_pill_transcript_scrolled,
};
use super::{draw_frame, load_golden, user_msg};
use crate::globals::register_globals;
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};
use gpui::{
    Modifiers, Pixels, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, VisualTestContext,
    WindowHandle, point, size,
};
use wings_ui::scale::px;

fn configure_short_narrow(ws: &mut WingsWorkspace, cx: &mut gpui::Context<WingsWorkspace>) {
    assert!(ws.apply_preset("overview-plain-agent-1-item", cx));
    ws.workspace.transcript.error_banner = None;
    ws.workspace.transcript.messages =
        vec![user_msg("u1", "Check the current build status.")].into();
    for agent in &mut ws.workspace.agents {
        if agent.card.profile == "primary-agent" {
            agent.card.display_name = "Hermes".into();
        }
    }
    ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
    cx.notify();
}

fn clearance_pad(win: &WindowHandle<WingsWorkspace>, vcx: &mut VisualTestContext) -> Pixels {
    draw_frame(vcx);
    let stage_y = vcx
        .debug_bounds("portal-chat-stage")
        .expect("stage")
        .origin
        .y;
    win.read_with(vcx, |ws, _| {
        ws.transcript_scroll.bounds().origin.y - stage_y
    })
    .expect("read scroll bounds")
}

#[test]
fn stage_pill_scroll_gate_clamps_overscroll_and_keeps_explicit_flags() {
    let gate = stage_pill_transcript_scrolled;
    // (a) Wheel overscroll on non-scrollable or sub-epsilon chats clamps to 0 / -max_y.
    assert!(!stage_pill_offset_is_scrolled(-20.0, 0.0));
    assert!(!gate(-20.0, 0.0, false, false, None));
    assert!(!gate(-20.0, 0.2, false, false, None));
    assert!(!gate(-20.0, -5.0, false, false, None));
    assert!(!gate(20.0, 100.0, false, false, None));
    assert!(!gate(-0.5, 100.0, false, false, None));
    assert!(gate(-0.6, 100.0, false, false, None));
    assert!(gate(-20.0, 100.0, false, false, None));

    // (b) Pending-bottom follow flag conservatively triggers clearance at offset 0.
    assert!(gate(0.0, 0.0, true, false, None));
    assert!(gate(0.0, 100.0, true, false, None));

    // (c) Explicit scroll_to_bottom / scroll_top remain active on frame 0 before layout.
    assert!(gate(0.0, 0.0, false, true, None));
    assert!(gate(0.0, 0.0, false, false, Some(24.0)));
    assert!(gate(0.0, 0.0, false, false, Some(0.6)));
    assert!(!gate(0.0, 0.0, false, false, Some(0.5)));
    assert!(!gate(0.0, 0.0, false, false, Some(0.0)));
    assert!(gate(0.0, 0.0, false, false, Some(f32::NAN)));

    // Non-finite offset or max_offset falls back conservatively to scrolled.
    for (off, max_y) in [
        (f32::NAN, 0.0),
        (f32::NEG_INFINITY, 100.0),
        (f32::INFINITY, 100.0),
        (0.0, f32::NAN),
        (0.0, f32::INFINITY),
    ] {
        assert!(gate(off, max_y, false, false, None), "({off}, {max_y})");
    }
}

#[gpui::test]
fn stage_pill_overscroll_pending_bottom_and_frame_zero_layout(cx: &mut gpui::TestAppContext) {
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts.clone(), cx)
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let pad = px(STAGE_PILL_CLEARANCE_PX);

    // (a) Non-scrollable narrow chat (max_offset.y == 0) ignores downward wheel overscroll.
    win.update(&mut vcx, |ws, _, cx| configure_short_narrow(ws, cx))
        .unwrap();
    assert_eq!(clearance_pad(&win, &mut vcx), px(0.0));
    let (max_y, center) = win
        .read_with(&vcx, |ws, _| {
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.bounds().center(),
            )
        })
        .unwrap();
    assert_eq!(max_y, px(0.0));
    win.update(&mut vcx, |ws, _, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-20.0)));
        cx.notify();
    })
    .unwrap();
    assert_eq!(clearance_pad(&win, &mut vcx), px(0.0));
    vcx.simulate_event(ScrollEvent {
        position: center,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    assert_eq!(clearance_pad(&win, &mut vcx), px(0.0));

    // (b) Pending-bottom follow flag with offset.y == 0 triggers clearance conservatively.
    win.update(&mut vcx, |ws, _, cx| {
        configure_short_narrow(ws, cx);
        ws.transcript_follow.pin_to_bottom(0.0, 0.0);
    })
    .unwrap();
    assert_eq!(clearance_pad(&win, &mut vcx), pad);

    // Whitespace-only branch_label matches sticky_prompt (Some(_) renders an outline badge).
    for blank in ["", "   "] {
        win.update(&mut vcx, |ws, _, cx| {
            configure_short_narrow(ws, cx);
            ws.workspace.transcript.messages[0].branch_label = Some(blank.into());
        })
        .unwrap();
        assert_eq!(clearance_pad(&win, &mut vcx), pad, "branch={blank:?}");
    }

    // (c) Explicit scroll_to_bottom / scroll_top still trigger clearance on frame 0 (max_y == 0).
    for (bot, top) in [(true, None), (false, Some(24.0))] {
        let fwin = cx.open_window(size(px(1440.0), px(900.0)), |_, cx| {
            let mut ws = WingsWorkspace::from_loaded(
                load_golden(),
                ConnectionMode::Fixture,
                opts.clone(),
                cx,
            );
            configure_short_narrow(&mut ws, cx);
            ws.workspace.scroll_to_bottom = bot;
            ws.workspace.scroll_top = top;
            ws
        });
        let mut fvcx = VisualTestContext::from_window(fwin.into(), cx);
        assert_eq!(clearance_pad(&fwin, &mut fvcx), pad, "({bot}, {top:?})");
    }
}
#[gpui::test]
fn stage_pill_inbox_first_row_stays_readable(cx: &mut gpui::TestAppContext) {
    use wings_transcript::model::{MessageRole, ToolCallItem, TranscriptMessage};
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    for width in [1440., 1024., 2000.] {
        let win = cx.open_window(size(px(width), px(760.)), |_, cx| {
            WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Fixture, opts.clone(), cx)
        });
        let mut v = VisualTestContext::from_window(win.into(), cx);
        for sidebar in [true, false] {
            for (selector, msg) in [
                (
                    "transcript-assistant-message",
                    TranscriptMessage {
                        id: "result".into(),
                        content: "ResultDefault".into(),
                        ..Default::default()
                    },
                ),
                (
                    "transcript-tool-card",
                    TranscriptMessage {
                        id: "run".into(),
                        tool_calls: vec![ToolCallItem {
                            id: "read".into(),
                            name: "read_file".into(),
                            status: wings_transcript::model::ToolCallStatus::Running,
                            title: "Read result".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                ),
                (
                    "transcript-system-notice-toggle",
                    TranscriptMessage {
                        id: "notice".into(),
                        role: MessageRole::System,
                        content: "Completed".into(),
                        notice_detail: Some("Details".into()),
                        ..Default::default()
                    },
                ),
                ("transcript-user-message", user_msg("prompt", "Hello")),
            ] {
                win.update(&mut v, |ws, _, cx| {
                    configure_short_narrow(ws, cx);
                    ws.shell.sidebar_open = sidebar;
                    ws.shell.overview_open = false;
                    ws.workspace.transcript.messages = vec![msg].into();
                    ws.workspace.transcript.refresh_facts();
                    cx.notify();
                })
                .unwrap();
                let pad = clearance_pad(&win, &mut v);
                let chip = v.debug_bounds("chat-agent-chip").expect("chip");
                let first = v
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("missing {selector}"));
                assert!(
                    !chip.intersects(&first),
                    "{selector} at {width}, sidebar={sidebar}: {chip:?} covers {first:?}"
                );
                if first.left() >= chip.right() {
                    assert_eq!(
                        pad,
                        px(0.),
                        "already clear: {selector} at {width}, sidebar={sidebar}"
                    );
                }
            }
        }
    }
}

#[gpui::test]
fn stage_pill_inbox_stream_keeps_reader_at_top(cx: &mut gpui::TestAppContext) {
    use wings_transcript::model::{MessageRole, TranscriptMessage};
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let win = cx.open_window(size(px(1440.), px(760.)), |_, cx| {
        WingsWorkspace::from_loaded(load_golden(), ConnectionMode::Connected, opts, cx)
    });
    let mut v = VisualTestContext::from_window(win.into(), cx);
    win.update(&mut v, |ws, _, cx| {
        configure_short_narrow(ws, cx);
        ws.shell.overview_open = false;
        let tr = &mut ws.workspace.transcript;
        tr.messages = vec![TranscriptMessage {
            id: "result".into(),
            content: "ResultDefault".into(),
            ..Default::default()
        }]
        .into();
        tr.messages.push(TranscriptMessage {
            id: "marker".into(),
            role: MessageRole::System,
            content: "Reading marker".into(),
            ..Default::default()
        });
        for i in 0..60 {
            tr.messages
                .push(user_msg(&format!("ask-{i}"), "Next question"));
        }
        tr.messages.push(TranscriptMessage {
            id: "tail".into(),
            role: MessageRole::Assistant,
            streaming: true,
            content: "Answer".into(),
            ..Default::default()
        });
        tr.refresh_facts();
        ws.transcript_scroll.scroll_to_bottom();
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    draw_frame(&mut v);
    let scroll = win
        .read_with(&v, |ws, _| ws.transcript_scroll.clone())
        .unwrap();
    assert!(scroll.offset().y < px(-100.));
    v.simulate_event(ScrollEvent {
        position: scroll.bounds().center(),
        delta: ScrollDelta::Pixels(point(px(0.), scroll.max_offset().y)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    draw_frame(&mut v);
    let marker = "msg-1-marker-system";
    let top = v
        .debug_bounds(marker)
        .expect("marker after first assistant")
        .origin
        .y;
    assert_eq!(scroll.offset().y, px(0.));
    assert!(scroll.bounds().top() >= v.debug_bounds("chat-agent-chip").unwrap().bottom());
    for delta in [" more", " details\n\nAnother paragraph"] {
        win.update(&mut v, |ws, _, cx| {
            let tr = &mut ws.workspace.transcript;
            tr.messages.last_mut().unwrap().content.push_str(delta);
            tr.refresh_facts();
            cx.notify();
        })
        .unwrap();
        draw_frame(&mut v);
        assert_eq!(scroll.offset().y, px(0.));
        assert_eq!(v.debug_bounds(marker).unwrap().origin.y, top);
    }
}
