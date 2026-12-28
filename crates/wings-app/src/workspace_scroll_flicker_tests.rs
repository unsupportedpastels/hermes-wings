//! Deterministic regression tests for chat scroll-to-bottom flicker fixes.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    IntoElement, Modifiers, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled,
    TestAppContext, TouchPhase, VisualTestContext, point, px, size,
};
use wings_transcript::derive_timeline_entries;
use wings_transcript::model::{
    AttachmentImage, AttachmentImageFormat, ErrorCardItem, MessageRole, TranscriptMessage,
    TranscriptState,
};
use wings_transcript::wait_status::WaitPhaseKind;
use wings_transcript::windowing::BLOCK_THRESHOLD;
use wings_ui::Theme;

use super::super::hold::content_signature;
use super::super::tests::{draw_frame, edit, long_transcript_workspace, open_ws, scroll_pos};
use super::super::timeline_glue::{is_clamped_edge_scroll, message_tops, on_wheel_reveal};
use super::build_active_long_session;
use crate::fixture_loader::LoadedWorkspace;
use crate::install_test_guards;
use crate::workspace::ConnectionMode;
use crate::workspace::stage_pill::STAGE_PILL_CLEARANCE_PX;
use crate::workspace::workspace_panes::{take_pane_render_counts, transcript_scroll_container};

#[path = "resize_tests.rs"]
mod resize_tests;

fn wheel(vcx: &mut VisualTestContext, pos: gpui::Point<gpui::Pixels>, dx: f32, dy: f32) {
    vcx.simulate_event(ScrollEvent {
        position: pos,
        delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
}

#[test]
fn transcript_scrollers_restrict_scroll_to_axis() {
    let handle = ScrollHandle::new();
    let mut scroller = transcript_scroll_container(&handle, Theme::dark().stage());
    assert_eq!(scroller.style().restrict_scroll_to_axis, Some(true));
    let _ = scroller.into_any_element();

    let gc_src = include_str!("group_chat_room_view.rs");
    let block = gc_src
        .split(".id(\"group-chat-room-scroll\")")
        .nth(1)
        .and_then(|s| s.split(".child(").next())
        .expect("group-chat-room-scroll block");
    assert!(block.contains(".overflow_y_scroll()"));
    assert!(block.contains(".restrict_scroll_to_axis()"));
}

#[test]
fn clamped_edge_scroll_predicate_preserves_unpinned_repin_and_horizontal() {
    // Bottom edge: swallow only when already following bottom.
    assert!(is_clamped_edge_scroll(-8.0, -500.0, 500.0, true));
    assert!(is_clamped_edge_scroll(-0.2, -502.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(-8.0, -500.0, 500.0, false));
    assert!(!is_clamped_edge_scroll(-8.0, -499.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(8.0, -500.0, 500.0, true));

    // Top edge: always swallow upward overscroll.
    assert!(is_clamped_edge_scroll(8.0, 0.0, 500.0, false));
    assert!(is_clamped_edge_scroll(8.0, 2.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(8.0, -1.0, 500.0, false));
    assert!(!is_clamped_edge_scroll(-8.0, 0.0, 500.0, true));

    // Non-scrollable (max_y == 0): swallow when pinned; allow downward re-pin when unpinned.
    assert!(is_clamped_edge_scroll(-10.0, 0.0, 0.0, true));
    assert!(!is_clamped_edge_scroll(-10.0, 0.0, 0.0, false));
    assert!(is_clamped_edge_scroll(10.0, 0.0, 0.0, false));

    // Horizontal-only and non-finite inputs are never swallowed.
    assert!(!is_clamped_edge_scroll(0.0, -500.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(0.0, 0.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(f32::NAN, -500.0, 500.0, true));
    assert!(!is_clamped_edge_scroll(-5.0, f32::NAN, 500.0, true));
    assert!(!is_clamped_edge_scroll(-5.0, -500.0, f32::INFINITY, true));
    assert!(!is_clamped_edge_scroll(-5.0, 0.0, -1.0, true));
}

#[test]
fn content_signature_tracks_wait_error_notice_and_attachment_images() {
    let mut tr = TranscriptState {
        messages: vec![TranscriptMessage::default()].into(),
        ..Default::default()
    };
    let mut prev = content_signature(&tr);
    let steps: [fn(&mut TranscriptState); 12] = [
        |t| t.provider_wait = Some("Retrying".into()),
        |t| t.wait.model_display = Some("Model A".into()),
        |t| t.wait.elapsed_s = 12,
        |t| t.wait.thinking_elapsed_s = 5,
        |t| t.wait.kind = WaitPhaseKind::HiddenThinking,
        |t| t.wait.compacting = true,
        |t| t.wait.drafting_verb = Some("Editing".into()),
        |t| t.wait.provider_wait = Some("Queued".into()),
        |t| {
            t.attachment_images.insert(
                "img-1".into(),
                AttachmentImage {
                    format: AttachmentImageFormat::Png,
                    bytes: Arc::from([1u8, 2, 3]),
                },
            );
        },
        |t| {
            t.messages[0].error_card = Some(ErrorCardItem {
                title: "Busy".into(),
                ..ErrorCardItem::default()
            });
        },
        |t| t.messages[0].notice_detail = Some("details".into()),
        |t| t.messages[0].notice_kind = Some("compaction".into()),
    ];
    for (idx, mutate) in steps.into_iter().enumerate() {
        mutate(&mut tr);
        let next = content_signature(&tr);
        assert_ne!(prev, next, "step {idx} did not change content_signature");
        prev = next;
    }
}

#[gpui::test]
fn horizontal_trackpad_drift_at_bottom_does_not_scroll_or_unpin(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("horiz-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0);
    let center = w
        .read_with(&v, |ws, _| {
            assert!(ws.transcript_follow.is_pinned() && !ws.workspace.composer.scrolled_up);
            ws.transcript_scroll.bounds().center()
        })
        .unwrap();

    let _ = take_pane_render_counts();
    wheel(&mut v, center, 6.0, 0.0);
    let counts = take_pane_render_counts();
    let (m1, o1) = scroll_pos(&w, &v);
    w.read_with(&v, |ws, _| {
        assert_eq!((m1, o1), (m0, -m0));
        assert!(ws.transcript_follow.is_pinned());
        assert!(!ws.workspace.composer.scrolled_up);
    })
    .unwrap();
    assert_eq!(counts.transcript, 0);
}

#[gpui::test]
fn bottom_overscroll_momentum_while_pinned_does_not_rerender(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("mom-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0);
    let center = w
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();
    let notifies = Rc::new(Cell::new(0usize));
    let nref = Rc::clone(&notifies);
    let entity = w.entity(&v).unwrap();
    let _sub = v.update(|_, app| app.observe(&entity, move |_, _| nref.set(nref.get() + 1)));
    let _ = take_pane_render_counts();

    for dy in [-12.0, -8.0, -4.0, -1.0, -0.2] {
        wheel(&mut v, center, 0.0, dy);
    }
    let counts = take_pane_render_counts();
    assert_eq!(scroll_pos(&w, &v), (m0, -m0));
    assert_eq!(notifies.get(), 0);
    assert_eq!(counts.transcript, 0);
    w.read_with(&v, |ws, _| {
        assert!(ws.transcript_follow.is_pinned());
        assert!(!ws.workspace.transcript.timeline.is_revealed());
        assert!(!ws.workspace.transcript.scrollbar.is_revealed());
    })
    .unwrap();

    // Upward overscroll while already at top is also suppressed.
    edit(&w, &mut v, |ws| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
    });
    draw_frame(&mut v);
    notifies.set(0);
    let _ = take_pane_render_counts();
    for dy in [12.0, 6.0, 1.0] {
        wheel(&mut v, center, 0.0, dy);
    }
    assert_eq!(scroll_pos(&w, &v).1, px(0.0));
    assert_eq!(notifies.get(), 0);
    assert_eq!(take_pane_render_counts().transcript, 0);
}

#[gpui::test]
fn fast_scroll_into_bottom_clears_scrolled_up_in_single_frame(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("fast-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    edit(&w, &mut v, |ws| {
        ws.workspace.composer.focused = false;
        ws.workspace.transcript.hide_timeline = true;
    });
    draw_frame(&mut v);
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(120.0);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    draw_frame(&mut v);
    let (m0, center) = w
        .read_with(&v, |ws, _| {
            assert!(ws.transcript_pill.is_visible());
            assert!(ws.workspace.composer.scrolled_up);
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.bounds().center(),
            )
        })
        .unwrap();

    let _ = take_pane_render_counts();
    wheel(&mut v, center, 0.0, -200.0);
    let counts = take_pane_render_counts();
    assert_eq!(scroll_pos(&w, &v), (m0, -m0));
    w.read_with(&v, |ws, _| {
        assert!(ws.transcript_follow.is_pinned());
        assert!(!ws.transcript_pill.is_visible());
        assert!(!ws.workspace.composer.scrolled_up);
    })
    .unwrap();
    assert_eq!(counts.transcript, 1);
}

#[gpui::test]
fn scroll_into_bottom_with_timeline_revealed_renders_once(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("tl-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    edit(&w, &mut v, |ws| {
        ws.workspace.transcript.hide_timeline = false;
    });
    draw_frame(&mut v);
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(20.0);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    w.update(&mut v, |ws, _, cx| on_wheel_reveal(ws, cx))
        .unwrap();
    draw_frame(&mut v);
    let (m0, center, entry_count) = w
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            let entries = derive_timeline_entries(&tr.messages);
            let last_user_id = &entries.last().unwrap().id;
            let rel_top = message_tops(ws).borrow().get(last_user_id).unwrap();
            assert!(rel_top > 8.0, "expected rel_top > 8.0, got {rel_top}");
            assert!(tr.timeline.is_visible());
            assert!(tr.timeline.active_index() < entries.len() - 1);
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.bounds().center(),
                entries.len(),
            )
        })
        .unwrap();

    let _ = take_pane_render_counts();
    wheel(&mut v, center, 0.0, -40.0);
    let counts = take_pane_render_counts();
    assert_eq!(scroll_pos(&w, &v), (m0, -m0));
    w.read_with(&v, |ws, _| {
        assert!(ws.transcript_follow.is_pinned());
        assert_eq!(
            ws.workspace.transcript.timeline.active_index(),
            entry_count - 1
        );
    })
    .unwrap();
    assert_eq!(counts.transcript, 1);
}

#[gpui::test]
fn stage_pill_clearance_toggle_on_short_chat_stays_single_frame_at_bottom(cx: &mut TestAppContext) {
    install_test_guards();
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden-state.json");
    let loaded = LoadedWorkspace::load_from_path(&path).expect("load golden fixture");
    let mut win_h = 900.0_f32;
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1440.0, win_h), cx);
    w.update(&mut v, |ws, _, cx| {
        assert!(ws.apply_preset("overview-plain-agent-1-item", cx));
        ws.workspace.active_session_id = Some("short-barely".into());
        ws.workspace.transcript.error_banner = None;
        ws.workspace.transcript.messages = vec![
            TranscriptMessage {
                id: "u1".into(),
                role: MessageRole::User,
                content: "Check the current build status.".into(),
                ..TranscriptMessage::default()
            },
            TranscriptMessage {
                id: "a1".into(),
                role: MessageRole::Assistant,
                content: (0..18)
                    .map(|i| format!("Assistant detail paragraph {i}."))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                ..TranscriptMessage::default()
            },
        ]
        .into();
        for agent in &mut ws.workspace.agents {
            if agent.card.profile == "primary-agent" {
                agent.card.display_name = "Hermes".into();
            }
        }
        cx.notify();
    })
    .unwrap();
    draw_frame(&mut v);
    draw_frame(&mut v);

    let pad_of = |vcx: &mut VisualTestContext| {
        let sy = vcx.debug_bounds("portal-chat-stage").unwrap().origin.y;
        w.read_with(vcx, |ws, _| ws.transcript_scroll.bounds().origin.y - sy)
            .unwrap()
    };

    // Tune window height so offset 0 leaves a barely-overflowing chat (`max_y` ~ 20px, clear == false).
    edit(&w, &mut v, |ws| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
    });
    draw_frame(&mut v);
    for _ in 0..8 {
        let m = f32::from(scroll_pos(&w, &v).0);
        if (m - 20.0).abs() <= 2.0 {
            break;
        }
        let step = if m == 0.0 { -120.0 } else { m - 20.0 };
        win_h = (win_h + step).max(260.0);
        v.simulate_resize(size(px(1440.0), px(win_h)));
        draw_frame(&mut v);
        edit(&w, &mut v, |ws| {
            ws.transcript_scroll.set_offset(point(px(0.0), px(0.0)));
        });
        draw_frame(&mut v);
    }
    let (old_max, old_off) = scroll_pos(&w, &v);
    let old_max_f = f32::from(old_max);
    assert!(
        old_max_f > 0.5 && old_max_f < 40.0,
        "expected barely overflowing chat, got max_y={old_max_f}"
    );
    assert_eq!(old_off, px(0.0));
    assert_eq!(pad_of(&mut v), px(0.0));
    let center = w
        .read_with(&v, |ws, _| ws.transcript_scroll.bounds().center())
        .unwrap();

    let _ = take_pane_render_counts();
    wheel(&mut v, center, 0.0, -(old_max_f + 10.0));
    let counts = take_pane_render_counts();
    let (new_max, new_off) = scroll_pos(&w, &v);
    assert!(
        (f32::from(new_max) - (old_max_f + STAGE_PILL_CLEARANCE_PX)).abs() <= 0.5,
        "old={old_max_f}, new={new_max:?}"
    );
    assert_eq!(new_off, -new_max);
    assert_eq!(pad_of(&mut v), px(STAGE_PILL_CLEARANCE_PX));
    assert!(
        w.read_with(&v, |ws, _| ws.transcript_follow.is_pinned())
            .unwrap()
    );
    assert_eq!(counts.transcript, 1);
}

#[gpui::test]
fn windowed_chat_bottom_overscroll_converges_without_extra_frame(cx: &mut TestAppContext) {
    install_test_guards();
    let count = BLOCK_THRESHOLD.max(48);
    let (w, mut v) = open_ws(
        long_transcript_workspace("win-1", count),
        ConnectionMode::Connected,
        (1200.0, 500.0),
        cx,
    );
    draw_frame(&mut v);
    draw_frame(&mut v);
    edit(&w, &mut v, |ws| {
        let y = -ws.transcript_scroll.max_offset().y + px(120.0);
        ws.transcript_scroll.set_offset(point(px(0.0), y));
    });
    draw_frame(&mut v);
    let (m0, center) = w
        .read_with(&v, |ws, _| {
            (
                ws.transcript_scroll.max_offset().y,
                ws.transcript_scroll.bounds().center(),
            )
        })
        .unwrap();

    let _ = take_pane_render_counts();
    wheel(&mut v, center, 0.0, -200.0);
    for _ in 0..3 {
        wheel(&mut v, center, 0.0, -5.0);
    }
    let counts = take_pane_render_counts();
    assert_eq!(scroll_pos(&w, &v), (m0, -m0));
    w.read_with(&v, |ws, _| {
        assert!(ws.transcript_follow.is_pinned());
        assert!(!ws.transcript_pill.is_visible());
        assert!(!ws.workspace.composer.scrolled_up);
        let slice = ws
            .transcript_follow
            .window_metrics
            .active()
            .unwrap()
            .last_slice()
            .unwrap();
        assert_eq!(slice.visible_end, count - 1);
    })
    .unwrap();
    assert_eq!(counts.transcript, 1);
}

#[gpui::test]
fn dock_growth_while_pinned_scrolls_to_bottom_on_first_frame(cx: &mut TestAppContext) {
    install_test_guards();
    let (mut loaded, _) = build_active_long_session(24);
    loaded.composer.background_task_count = 0;
    loaded.composer.show_status_grip = false;
    let (w, mut v) = open_ws(loaded, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    draw_frame(&mut v);
    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(100.0) && o0 == -m0);

    let entity = w.entity(&v).unwrap();
    let (m1, o1) = v.update(|win, app| {
        entity.update(app, |ws, _| {
            ws.workspace.composer.background_task_count = 1;
        });
        win.refresh();
        win.draw(app).clear(app);
        let ws = entity.read(app);
        (
            ws.transcript_scroll.max_offset().y,
            ws.transcript_scroll.offset().y,
        )
    });
    assert!(m1 > m0, "dock grew: {m0:?} -> {m1:?}");
    assert_eq!(o1, -m1, "must land at bottom on Frame N");
}
