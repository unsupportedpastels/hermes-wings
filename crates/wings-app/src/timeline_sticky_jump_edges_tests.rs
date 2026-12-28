//! Edge cases for quote-reply positioning: short pages, resize, scale, cancellation, ownership.
use super::super::*;
use super::{
    assert_visible_and_selectable, click_quote_header_and_load_whole, frames, open_live_with_tail,
    return_via_latest, sticky_band_bottom, uq, uq_rows, wheel,
};
use crate::workspace::tl::navigation;
use gpui::{MouseButton, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase};
use wings_transcript::model::{MessageRole, TranscriptMessage};
use wings_ui::scale::{self, design};

struct ScaleReset;
impl Drop for ScaleReset {
    fn drop(&mut self) {
        scale::set_interface_scale(1.0);
        scale::set_chat_text_percent(scale::DEFAULT_CHAT_TEXT_PERCENT);
    }
}

#[gpui::test]
fn short_pages_and_unwindowed_scroll_stay_selectable(cx: &mut TestAppContext) {
    // 1. Short non-scrollable live chat (4 rows, max_offset == 0).
    let mut short = uq_rows(6, 4);
    short[2]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, short, 4, (1280., 640.));
    w.read_with(&v, |ws, _| {
        assert_eq!(ws.transcript_scroll.max_offset().y, px(0.));
    })
    .unwrap();
    let at = v.debug_bounds(HEADER).expect("short header").center();
    v.simulate_click(at, Modifiers::none());
    frames(&mut v, 4);
    assert_visible_and_selectable(w, &mut v, &uq(7), None, true, "short-live-row7");
    w.read_with(&v, |ws, _| {
        assert_eq!(ws.transcript_scroll.offset().y, px(0.))
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());

    // 2. Short scrollable unwindowed chat (14 rows, < BLOCK_THRESHOLD = 32).
    let mut unwin = uq_rows(6, 14);
    for r in &mut unwin {
        let s = r["content"].as_str().unwrap().to_owned();
        r["content"] = json!(format!("{s}\n\nsecond\n\nthird"));
    }
    unwin[12]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":11,"excerpt":uq(11)}});
    let (l2, w2, mut v2, mut rx2) = open_live_with_tail(cx, unwin, 14, (1000., 400.));
    w2.read_with(&v2, |ws, _| {
        assert!(design(ws.transcript_scroll.max_offset().y) > 100.0);
    })
    .unwrap();
    let at2 = v2.debug_bounds(HEADER).expect("unwin header").center();
    v2.simulate_click(at2, Modifiers::none());
    frames(&mut v2, 6);
    assert_visible_and_selectable(w2, &mut v2, &uq(11), None, false, "unwindowed-row11");
    assert!(drain_rpcs(&mut rx2).is_empty() && l2.accept().is_err());

    // 3. Detached short final historical page (3 rows, max_offset == 0) + Latest return.
    let (l3, w3, mut v3, mut rx3) =
        open_live_with_tail(cx, uq_rows(1000, 30), 10000, (1280., 640.));
    let mut last_page = uq_rows(127, 3);
    last_page[0]["content"] = json!("turn 127");
    last_page[1]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":127,"excerpt":"turn 127"}});
    index(&mut v3, &l3);
    click(&mut v3, 2);
    let mut mid_page = uq_rows(8, 120);
    mid_page[0]["content"] = json!("turn 8");
    answer(
        take(&l3, "around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":mid_page,
            "pagination":{"offset":2,"returned":120,"has_older":true,"has_newer":true}}),
    );
    settle(w3, &mut v3, "turn 8");
    click(&mut v3, 3);
    answer(
        take(&l3, "order=oldest&offset=121&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":last_page,
            "pagination":{"offset":121,"returned":3,"has_more":false}}),
    );
    settle(w3, &mut v3, "turn 127");
    drain_rpcs(&mut rx3);
    let at3 = v3
        .debug_bounds(HEADER)
        .expect("short final header")
        .center();
    v3.simulate_click(at3, Modifiers::none());
    frames(&mut v3, 4);
    assert_visible_and_selectable(w3, &mut v3, "turn 127", None, true, "short-final-hist");
    assert!(drain_rpcs(&mut rx3).is_empty() && l3.accept().is_err());
    return_via_latest(&l3, w3, &mut v3, &mut rx3, &uq(1029));
}

#[gpui::test]
fn resize_and_chat_scale_keep_quoted_target_clear(cx: &mut TestAppContext) {
    let _reset = ScaleReset;
    let mut tail = uq_rows(1000, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, tail, 152, (1280., 640.));
    let at = v.debug_bounds(HEADER).expect("header").center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
    let (tx, wait) = std::sync::mpsc::channel();
    w.update(&mut v, |_, _, cx| {
        cx.global_mut::<Pcg>().0.poll_history(move || {
            let _ = tx.send(());
        });
    })
    .unwrap();
    let socket = take(&l, "before_cursor=before");
    // Resize smaller and bump chat text size while the history read is in flight.
    v.simulate_resize(size(px(820.), px(420.)));
    scale::set_chat_text_percent(125);
    frames(&mut v, 3);
    let full = uq_rows(6, 122);
    answer(
        socket,
        json!({"session_id":SID,"profile":PROFILE,"messages":full,
            "pagination":{"limit":500,"returned":122,"order":"latest","has_more":false}}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    w.update(&mut v, |ws, win, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        crate::live_client::live_pump::sync_for_window(ws, win, cx, false);
        cx.notify();
    })
    .unwrap();
    frames(&mut v, 16);
    assert_visible_and_selectable(w, &mut v, &uq(7), None, true, "resized-scaled-row7");

    // Also resize before an in-memory jump to mid-chat row 51.
    let measured = |v: &VisualTestContext| {
        w.read_with(v, |ws, _| {
            let metrics = ws.transcript_follow.window_metrics.active().unwrap();
            assert_eq!(
                metrics.measured_len(),
                ws.workspace.transcript.messages.len()
            );
            assert_eq!(
                metrics.measured_width(),
                ws.transcript_scroll.bounds().size.width
            );
            metrics.measured_width()
        })
        .unwrap()
    };
    let narrow = measured(&v);
    v.simulate_resize(size(px(960.), px(380.)));
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.transcript.selection.clear();
        cx.notify();
    })
    .unwrap();
    frames(&mut v, 3);
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(
            Action::JumpToReply("history-synthetic-reply-row-51".into()),
            win,
            cx,
        );
    })
    .unwrap();
    frames(&mut v, 10);
    assert!(measured(&v) > narrow, "changed column must remeasure");
    assert_visible_and_selectable(w, &mut v, &uq(51), None, true, "resized-mid-row51");
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());
}

#[gpui::test]
fn canceled_rebound_and_other_machine_foreground(cx: &mut TestAppContext) {
    // 1. Other machine / peer tab in foreground with colliding session & durable row ID 7.
    let mut tail = uq_rows(1000, 30);
    tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l, w, mut v, mut rx) = open_live_with_tail(cx, tail, 152, (1280., 640.));
    w.update(&mut v, |ws, _, _| ws.live.multi_window_pinned = true)
        .unwrap();
    let at = v.debug_bounds(HEADER).expect("header").center();
    v.simulate_click(at, Modifiers::none());
    v.run_until_parked();
    let (tx, wait) = std::sync::mpsc::channel();
    w.update(&mut v, |_, _, cx| {
        cx.global_mut::<Pcg>().0.poll_history(move || {
            let _ = tx.send(());
        });
    })
    .unwrap();
    let socket = take(&l, "before_cursor=before");
    w.update(&mut v, |_, _, cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        let mut peer = wings_protocol::core::Tab::default();
        peer.view_id = c.tabs[0].view_id + 1;
        peer.profile = "peer-machine-agent".into();
        peer.chat.stored = SID.into();
        let row = peer.chat.push("assistant", "peer-machine-collision".into());
        peer.chat.rows[row].durable_id = Some(7);
        c.tabs.push(peer);
        assert!(c.select_silent(1));
    })
    .unwrap();
    let full = uq_rows(6, 122);
    answer(
        socket,
        json!({"session_id":SID,"profile":PROFILE,"messages":full,
            "pagination":{"limit":500,"returned":122,"order":"latest","has_more":false}}),
    );
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    w.update(&mut v, |ws, win, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        crate::live_client::live_pump::sync_for_window(ws, win, cx, false);
        cx.notify();
    })
    .unwrap();
    frames(&mut v, 16);
    w.read_with(&v, |_, cx| assert_eq!(cx.global::<Pcg>().0.selected, 1))
        .unwrap();
    assert_visible_and_selectable(w, &mut v, &uq(7), None, true, "other-machine-fg-row7");
    assert!(drain_rpcs(&mut rx).is_empty() && l.accept().is_err());

    // 2. Canceled by Latest while in flight -> returns to live tail, no pulse.
    let (l2, w2, mut v2, mut rx2) =
        open_live_with_tail(cx, uq_rows(1000, 30), 10000, (1280., 640.));
    let mut page = uq_rows(8, 120);
    page[0]["content"] = json!("turn 8");
    page[118]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    index(&mut v2, &l2);
    click(&mut v2, 2);
    answer(
        take(&l2, "around?row_id=8&"),
        json!({"session_id":SID,"profile":PROFILE,"messages":page,
            "pagination":{"offset":2,"returned":120,"has_older":true,"has_newer":true}}),
    );
    settle(w2, &mut v2, "turn 8");
    drain_rpcs(&mut rx2);
    wheel(w2, &mut v2, -30000.);
    frames(&mut v2, 3);
    let hdr2 = v2.debug_bounds(HEADER).unwrap().center();
    v2.simulate_click(hdr2, Modifiers::none());
    v2.run_until_parked();
    let (tx2, wait2) = std::sync::mpsc::channel();
    w2.update(&mut v2, |_, _, cx| {
        cx.global_mut::<Pcg>().0.poll_history(move || {
            let _ = tx2.send(());
        });
    })
    .unwrap();
    let sock2 = take(&l2, "before_cursor=before");
    // Scroll up so Latest is mounted in live mode while whole read is still pending, then click it.
    wheel(w2, &mut v2, 200.);
    frames(&mut v2, 2);
    let lat2 = v2.debug_bounds(LATEST).unwrap().center();
    v2.simulate_click(lat2, Modifiers::none());
    draw(&mut v2);
    answer(
        sock2,
        json!({"session_id":SID,"profile":PROFILE,"messages":uq_rows(6, 122),
            "pagination":{"limit":500,"returned":122,"order":"latest","has_more":false}}),
    );
    wait2.recv_timeout(Duration::from_secs(5)).unwrap();
    w2.update(&mut v2, |ws, win, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        crate::live_client::live_pump::sync_for_window(ws, win, cx, false);
        cx.notify();
    })
    .unwrap();
    frames(&mut v2, 12);
    w2.read_with(&v2, |ws, _| {
        assert!(!navigation::historical(ws));
        assert!(ws.transcript_follow.can_auto_follow());
        assert!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .is_none()
        );
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx2).is_empty() && l2.accept().is_err());

    // 3. Rebound binding before completion cancels the jump cleanly.
    let mut tail3 = uq_rows(1000, 30);
    tail3[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":7,"excerpt":uq(7)}});
    let (l3, w3, mut v3, mut rx3) = open_live_with_tail(cx, tail3, 152, (1280., 640.));
    let hdr3 = v3.debug_bounds(HEADER).unwrap().center();
    v3.simulate_click(hdr3, Modifiers::none());
    v3.run_until_parked();
    let (tx3, wait3) = std::sync::mpsc::channel();
    w3.update(&mut v3, |_, _, cx| {
        cx.global_mut::<Pcg>().0.poll_history(move || {
            let _ = tx3.send(());
        });
    })
    .unwrap();
    let sock3 = take(&l3, "before_cursor=before");
    let before_off = w3
        .read_with(&v3, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    w3.update(&mut v3, |_, _, cx| {
        cx.global_mut::<Pcg>().0.binding += 1;
        cx.notify();
    })
    .unwrap();
    answer(
        sock3,
        json!({"session_id":SID,"profile":PROFILE,"messages":uq_rows(6, 122),
            "pagination":{"limit":500,"returned":122,"order":"latest","has_more":false}}),
    );
    wait3.recv_timeout(Duration::from_secs(5)).unwrap();
    w3.update(&mut v3, |ws, win, cx| {
        cx.global_mut::<Pcg>().0.poll_history(|| {});
        crate::live_client::live_pump::sync_for_window(ws, win, cx, false);
        cx.notify();
    })
    .unwrap();
    frames(&mut v3, 10);
    w3.read_with(&v3, |ws, _| {
        assert!(
            ws.workspace
                .transcript
                .selection
                .reply_highlight_target()
                .is_none()
        );
        assert_eq!(ws.transcript_scroll.offset().y, before_off);
    })
    .unwrap();
    let _ = drain_rpcs(&mut rx3);
    assert!(l3.accept().is_err());
}

#[gpui::test]
fn sticky_mouse_wheel_and_idempotency_preserved(cx: &mut TestAppContext) {
    // Active sticky prompt stays clickable/blocking on itself; wheel cancels settle & never fights.
    let mut loaded = LoadedWorkspace::empty(None);
    (loaded.active_profile, loaded.active_session_id) = ("default".into(), Some("mouse-1".into()));
    for i in 0..20usize {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("p-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("pre-{i:02}"),
            ..Default::default()
        });
    }
    loaded.transcript.messages.push(TranscriptMessage {
        id: "u-pin".into(),
        role: MessageRole::User,
        content: "pinned prompt header text".into(),
        ..Default::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "a-long".into(),
        role: MessageRole::Assistant,
        content: (0..24)
            .map(|k| format!("under-sticky-line-{k:02}"))
            .collect::<Vec<_>>()
            .join("\n\n"),
        ..Default::default()
    });
    loaded.transcript.messages.push(TranscriptMessage {
        id: "a-target".into(),
        role: MessageRole::Assistant,
        content: "uq-second-reply-ok".into(),
        ..Default::default()
    });
    for i in 30..60usize {
        loaded.transcript.messages.push(TranscriptMessage {
            id: format!("p-{i}"),
            role: if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            },
            content: format!("post-{i:02}"),
            ..Default::default()
        });
    }
    loaded.transcript.refresh_facts();
    install_test_guards();
    let opts = RuntimeOptions::default();
    cx.update(|cx| register_globals(cx, opts.clone(), None));
    let w = cx.open_window(size(px(1100.), px(500.)), |_, cx| {
        WingsWorkspace::from_loaded(loaded, ConnectionMode::Connected, opts.clone(), cx)
    });
    let mut v = VisualTestContext::from_window(w.into(), cx);
    frames(&mut v, 4);

    // Back-to-back JumpToReply before prepaint is idempotent.
    w.update(&mut v, |ws, win, cx| {
        ws.handle_transcript_action_in(Action::JumpToReply("a-target".into()), win, cx);
        let y1 = ws.transcript_scroll.offset().y;
        ws.handle_transcript_action_in(Action::JumpToReply("a-target".into()), win, cx);
        let y2 = ws.transcript_scroll.offset().y;
        assert_eq!(
            y1, y2,
            "back-to-back jump before prepaint must be idempotent"
        );
    })
    .unwrap();
    frames(&mut v, 8);
    let chk = assert_visible_and_selectable(
        w,
        &mut v,
        "uq-second-reply-ok",
        Some(true),
        true,
        "active-sticky-second-reply",
    );

    // Clicking inside the opaque sticky band must not select text behind it.
    let sb = sticky_band_bottom(&mut v, chk.vp).expect("sticky band");
    w.update(&mut v, |ws, _, cx| {
        ws.workspace.transcript.selection.clear();
        cx.notify();
    })
    .unwrap();
    draw(&mut v);
    let band_y = chk.vp.origin.y + px(design(sb - chk.vp.origin.y) * 0.5);
    let bx1 = chk.block.origin.x + px(2.0);
    let bx2 = chk.block.origin.x + px(140.0);
    v.simulate_mouse_move(point(bx1, band_y), None, Modifiers::none());
    v.simulate_mouse_down(point(bx1, band_y), MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(
        point(bx2, band_y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    v.simulate_mouse_up(point(bx2, band_y), MouseButton::Left, Modifiers::none());
    draw(&mut v);
    let band_sel = w
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            tr.selection.selected_text(&tr.messages)
        })
        .unwrap();
    assert!(
        !band_sel.contains("under-sticky-line"),
        "sticky band must keep blocking clicks behind it, got {band_sel:?}"
    );

    // User wheel scroll after a quote jump moves freely and is never pulled back.
    let before_wheel = w
        .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    let center = chk.vp.center();
    v.simulate_event(ScrollEvent {
        position: center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-180.))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: ScrollSource::Pointer,
    });
    frames(&mut v, 8);
    let after_wheel = w
        .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert!(
        design(after_wheel) < design(before_wheel) - 100.0,
        "wheel must not be pulled back: {before_wheel:?} -> {after_wheel:?}"
    );

    // Superseding quote jump lands on the replacement; direct set_offset cancels pending settle.
    w.update(&mut v, |ws, win, cx| {
        ws.workspace.transcript.selection.clear();
        ws.handle_transcript_action_in(Action::JumpToReply("p-5".into()), win, cx);
        ws.handle_transcript_action_in(Action::JumpToReply("p-11".into()), win, cx);
    })
    .unwrap();
    frames(&mut v, 10);
    assert_visible_and_selectable(w, &mut v, "pre-11", None, true, "superseded-quote-p11");
    let jumped_to = w
        .update(&mut v, |ws, win, cx| {
            ws.workspace.transcript.selection.clear();
            ws.handle_transcript_action_in(Action::JumpToReply("p-45".into()), win, cx);
            let manual = ws.transcript_scroll.offset().y + px(120.);
            ws.transcript_scroll.set_offset(point(px(0.), manual));
            manual
        })
        .unwrap();
    frames(&mut v, 8);
    let after_manual = w
        .read_with(&v, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert!(
        (design(after_manual) - design(jumped_to)).abs() <= 2.0,
        "manual offset jump must cancel settle: {jumped_to:?} -> {after_manual:?}"
    );

    // Wheel immediately after heterogeneous prepend jump cancels pending settle.
    let mut tall_tail = super::uq_rows_sized(1000, 30, 12);
    tall_tail[28]["display_metadata"] =
        json!({"reply_to":{"author":"assistant","row_id":51,"excerpt":uq(51)}});
    let (l, w2, mut v2, _rx) = open_live_with_tail(cx, tall_tail, 152, (1280., 640.));
    click_quote_header_and_load_whole(&l, w2, &mut v2, &uq_rows(6, 122));
    let settled = w2
        .read_with(&v2, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    wheel(w2, &mut v2, -220.);
    frames(&mut v2, 10);
    let moved = w2
        .read_with(&v2, |ws, _| ws.transcript_scroll.offset().y)
        .unwrap();
    assert!(design(moved) < design(settled) - 150.0);
}
