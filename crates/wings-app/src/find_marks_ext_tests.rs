use gpui::{VisualTestContext, WindowHandle};
use wings_transcript::find::marks::{
    FindMark, debug_pinned_scroller_count, debug_sub_scroller_offsets, has_find_frame,
    has_pinned_scrollers,
};
use wings_transcript::model::MessageRole;

use crate::ConnectionMode;
use crate::workspace::{WingsWorkspace, find_glue};

use super::{msg, open_ws, pump, pump_n, read_marks, send, set_query};

fn min_sub_scroll_x(win: &WindowHandle<WingsWorkspace>, vcx: &VisualTestContext) -> f32 {
    win.read_with(vcx, |ws, _| {
        debug_sub_scroller_offsets(&ws.workspace.transcript.selection)
            .into_iter()
            .map(|p| f32::from(p.x))
            .fold(0.0_f32, f32::min)
    })
    .unwrap()
}

fn wide_code_msg(id: &str) -> wings_transcript::model::TranscriptMessage {
    let pad = "abcd_".repeat(45);
    let code = format!("```rust\nlet padding = \"{pad}\"; let far_signal = 1;\n```");
    msg(id, MessageRole::Assistant, &code)
}

#[gpui::test]
fn find_marks_inline_link_is_opaque_and_hidden_url_does_not_shift_active(
    cx: &mut gpui::TestAppContext,
) {
    let body = "Check the signal path, verify the signal timing, and log the final signal count.\n\n\
                Inspect `signal_bus` or open the [signal routing guide](https://example.test/signal) before editing.";
    let (win, mut vcx) = open_ws(cx, vec![msg("a1", MessageRole::Assistant, body)]);
    pump_n(&mut vcx, 2);

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    set_query(win, &mut vcx, "signal");
    pump_n(&mut vcx, 3);

    let marks = read_marks(win, &vcx);
    assert_eq!(marks.len(), 5, "expected 5 visible marks, got {marks:?}");
    for (i, m) in marks.iter().enumerate() {
        assert!(
            (m.bg.a - 1.0).abs() < 0.001,
            "mark[{i}] must be opaque (not translucent atomic fallback), got {m:?}"
        );
    }
    let active_idx = |ms: &[FindMark]| ms.iter().position(|m| m.active);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.transcript.find.matches.len())
            .unwrap(),
        5,
        "hidden URL must not be counted (5 visible matches, not 6)"
    );
    assert_eq!(
        active_idx(&marks),
        Some(0),
        "hit 1/5 must highlight first prose signal"
    );

    send(win, &mut vcx, "enter");
    pump_n(&mut vcx, 2);
    let m1 = read_marks(win, &vcx);
    assert_eq!(
        active_idx(&m1),
        Some(1),
        "hit 2/5 must highlight second prose signal, not shift"
    );

    send(win, &mut vcx, "enter");
    send(win, &mut vcx, "enter");
    pump_n(&mut vcx, 2);
    let m3 = read_marks(win, &vcx);
    assert_eq!(
        active_idx(&m3),
        Some(3),
        "hit 4/5 must highlight inline code signal_bus"
    );

    send(win, &mut vcx, "enter");
    pump_n(&mut vcx, 2);
    let m4 = read_marks(win, &vcx);
    assert_eq!(
        active_idx(&m4),
        Some(4),
        "hit 5/5 must highlight link label signal"
    );
    assert!(
        (m4[4].bg.a - 1.0).abs() < 0.001,
        "active link mark must be opaque"
    );
    let full_link_w = f32::from(m4[4].bounds.size.width);

    // Stepping past the last visible match wraps straight back to 1/5 (never landing on the URL).
    send(win, &mut vcx, "enter");
    pump_n(&mut vcx, 2);
    let m5 = read_marks(win, &vcx);
    assert_eq!(
        active_idx(&m5),
        Some(0),
        "hit after 5/5 must wrap directly back to 1/5 without stopping on hidden URL"
    );

    // Partial match inside the link highlights only the matched slice, not the whole link word.
    set_query(win, &mut vcx, "sig");
    pump_n(&mut vcx, 2);
    let mp = read_marks(win, &vcx);
    assert_eq!(mp.len(), 5);
    let part_link_w = f32::from(mp[4].bounds.size.width);
    assert!(
        part_link_w < full_link_w - 6.0,
        "partial link match 'sig' ({part_link_w}px) must be narrower than 'signal' ({full_link_w}px)"
    );
}

#[gpui::test]
fn find_marks_preserves_sub_scroll_offset_after_escape(cx: &mut gpui::TestAppContext) {
    let (win, mut vcx) = open_ws(cx, vec![wide_code_msg("a1")]);
    pump_n(&mut vcx, 2);

    send(win, &mut vcx, "secondary-f");
    pump(&mut vcx);
    set_query(win, &mut vcx, "far_signal");
    pump_n(&mut vcx, 5);

    let scrolled_x = min_sub_scroll_x(&win, &vcx);
    assert!(
        scrolled_x < -40.0,
        "expected horizontal scroll left, got {scrolled_x}"
    );

    send(win, &mut vcx, "escape");
    pump_n(&mut vcx, 3);
    let after_escape_x = min_sub_scroll_x(&win, &vcx);
    assert!(
        (after_escape_x - scrolled_x).abs() < 2.0,
        "closing find must preserve code-block horizontal scroll: before={scrolled_x} after={after_escape_x}"
    );
    assert!(
        !win.read_with(&vcx, |ws, _| has_find_frame(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "closing find must release find_frame_active immediately even when a handle stays pinned"
    );
}

#[gpui::test]
fn find_marks_pinned_scrollers_clear_on_chat_and_connection_change(cx: &mut gpui::TestAppContext) {
    // Two wide code blocks: only the second is scrolled via find.
    let (w1, mut v1) = open_ws(
        cx,
        vec![
            msg(
                "u0",
                MessageRole::Assistant,
                &format!("```rust\nlet quiet = \"{}\";\n```", "q".repeat(160)),
            ),
            wide_code_msg("a1"),
        ],
    );
    let (w2, mut v2) = open_ws(cx, vec![wide_code_msg("a1")]);
    for (win, vcx) in [(&w1, &mut v1), (&w2, &mut v2)] {
        win.update(vcx, |ws, _, cx| {
            ws.workspace.active_session_id = Some("sess-a".into());
            cx.notify();
        })
        .unwrap();
        pump_n(vcx, 2);
        send(*win, vcx, "secondary-f");
        pump(vcx);
        set_query(*win, vcx, "far_signal");
        pump_n(vcx, 5);
        send(*win, vcx, "escape");
        pump_n(vcx, 2);
        assert_eq!(
            win.read_with(vcx, |ws, _| debug_pinned_scroller_count(
                &ws.workspace.transcript.selection
            ))
            .unwrap(),
            1,
            "only the scrolled box (not the unscrolled first code block) may stay pinned"
        );
    }

    // Switching chats while find is closed drops w1's pinned handle (even with colliding msg_id
    // "a1") and never touches w2.
    w1.update(&mut v1, |ws, w, cx| {
        ws.workspace.active_session_id = Some("sess-b".into());
        find_glue::sync_scope(ws, Some(w), cx);
        cx.notify();
    })
    .unwrap();
    pump_n(&mut v1, 2);
    assert!(
        !w1.read_with(&v1, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "switching session while closed must clear pinned handles"
    );
    assert_eq!(
        w2.read_with(&v2, |ws, _| debug_pinned_scroller_count(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        1,
        "window 2 must keep its own pinned handle"
    );

    // Switching chats while find is OPEN with a scrolled box must not attribute sess-b's handle
    // to sess-c.
    send(w1, &mut v1, "secondary-f");
    pump(&mut v1);
    set_query(w1, &mut v1, "far_signal");
    pump_n(&mut v1, 5);
    assert!(min_sub_scroll_x(&w1, &v1) < -40.0);
    w1.update(&mut v1, |ws, w, cx| {
        ws.workspace.active_session_id = Some("sess-c".into());
        find_glue::sync_scope(ws, Some(w), cx);
        cx.notify();
    })
    .unwrap();
    pump_n(&mut v1, 2);
    assert!(
        !w1.read_with(&v1, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "switching session while find is open must drop the old chat's scrolled handle"
    );
    assert!(
        !w1.read_with(&v1, |ws, _| has_find_frame(
            &ws.workspace.transcript.selection
        ))
        .unwrap()
    );

    // Connection generation change drops w2's pinned handle.
    w2.update(&mut v2, |ws, w, cx| {
        ws.live.connection_generation = ws.live.connection_generation.wrapping_add(1);
        find_glue::sync_scope(ws, Some(w), cx);
        cx.notify();
    })
    .unwrap();
    assert!(
        !w2.read_with(&v2, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "connection_generation bump must clear pinned handles"
    );

    // Re-pin on w2, then change connection_mode -> clears pinned handle.
    send(w2, &mut v2, "secondary-f");
    pump(&mut v2);
    set_query(w2, &mut v2, "far_signal");
    pump_n(&mut v2, 5);
    send(w2, &mut v2, "escape");
    pump_n(&mut v2, 2);
    assert!(
        w2.read_with(&v2, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap()
    );
    w2.update(&mut v2, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        find_glue::sync_scope(ws, Some(w), cx);
        cx.notify();
    })
    .unwrap();
    assert!(
        !w2.read_with(&v2, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "connection_mode change must clear pinned handles"
    );
}

#[gpui::test]
fn find_marks_pinned_scrollers_clear_on_secondary_page_without_affecting_peer(
    cx: &mut gpui::TestAppContext,
) {
    use std::time::Instant;
    use wings_shell::model::NavDestination;

    let (w1, mut v1) = open_ws(cx, vec![wide_code_msg("a1")]);
    let (w2, mut v2) = open_ws(cx, vec![wide_code_msg("a1")]);
    for (win, vcx) in [(&w1, &mut v1), (&w2, &mut v2)] {
        win.update(vcx, |ws, _, cx| {
            ws.workspace.active_session_id = Some("sess-shared".into());
            cx.notify();
        })
        .unwrap();
        pump_n(vcx, 2);
        send(*win, vcx, "secondary-f");
        pump(vcx);
        set_query(*win, vcx, "far_signal");
        pump_n(vcx, 5);
        send(*win, vcx, "escape");
        pump_n(vcx, 2);
        assert_eq!(
            win.read_with(vcx, |ws, _| debug_pinned_scroller_count(
                &ws.workspace.transcript.selection
            ))
            .unwrap(),
            1
        );
    }

    // Navigating Window 1 to an embedded page drops Window 1's pinned handle and closes nothing in Window 2.
    w1.update(&mut v1, |ws, w, cx| {
        ws.navigate_to(NavDestination::Settings, Instant::now(), w, cx);
    })
    .unwrap();
    pump_n(&mut v1, 2);
    assert!(
        !w1.read_with(&v1, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        "navigating w1 to Settings must drop w1 pinned scroller"
    );
    assert_eq!(
        w2.read_with(&v2, |ws, _| debug_pinned_scroller_count(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        1,
        "w2 pinned scroller must stay intact when w1 opens a secondary page"
    );

    // Returning w1 to Chats leaves w1 clean while w2 stays pinned.
    w1.update(&mut v1, |ws, w, cx| {
        ws.navigate_to(NavDestination::Chats, Instant::now(), w, cx);
    })
    .unwrap();
    pump_n(&mut v1, 2);
    assert!(
        !w1.read_with(&v1, |ws, _| has_pinned_scrollers(
            &ws.workspace.transcript.selection
        ))
        .unwrap()
    );
    assert_eq!(
        w2.read_with(&v2, |ws, _| debug_pinned_scroller_count(
            &ws.workspace.transcript.selection
        ))
        .unwrap(),
        1
    );
}
