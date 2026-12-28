//! Mounted regression tests for returning to a previously visited group room without losing
//! reading position (250, 2,000, < 32 messages, two-part arrival, new tail messages, width
//! change while away, and leaving at the end).

use gpui::{TestAppContext, VisualTestContext, WindowHandle, size};
use serde_json::{Value, json};
use wings_protocol::groups_room::CanonicalRoomEvent;
use wings_ui::scale::{self, DEFAULT_CHAT_TEXT_PERCENT, design, px};

use super::super::room::{close_active_room_silent, open_room_by_key};
use super::attachments::tests::upd;
use super::parity_tests::{Live, draw, member, room};
use crate::workspace::WingsWorkspace as Ws;

fn mixed_event(i: usize, tall: bool) -> CanonicalRoomEvent {
    let seq = (i + 1) as u64;
    let text = if tall || i % 8 == 7 {
        let mut s = format!(
            "RET-{i:04} multi-paragraph summary with enough prose words to wrap cleanly when the room narrows from 1200 to 720 pixels.\n\nSecond paragraph describing scroll return behavior and height measurement across row {i}.\n\n```rust\n"
        );
        for line in 0..8 {
            s.push_str(&format!(
                "fn row_{i}_{line}(x: usize) -> usize {{ x + {line} }}\n"
            ));
        }
        s.push_str("```");
        s
    } else if i.is_multiple_of(2) {
        format!("RET-{i:04} user prompt message number {i} in the canonical room transcript.")
    } else {
        format!(
            "RET-{i:04} member reply {i}: {}",
            "The room transcript wraps across narrow columns cleanly when resized. "
                .repeat(1 + i % 3)
                .trim_end()
        )
    };
    let val = if i.is_multiple_of(2) {
        json!({
            "seq": seq, "event_id": format!("e{seq}"), "room_id": "r1",
            "kind": "message.user", "actor": { "kind": "user", "id": "u1" },
            "payload": { "text": text }
        })
    } else {
        json!({
            "seq": seq, "event_id": format!("e{seq}"), "room_id": "r1",
            "kind": "message.member", "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": text }
        })
    };
    serde_json::from_value(val).unwrap()
}

fn make_events(count: usize, tall: bool) -> Vec<CanonicalRoomEvent> {
    (0..count).map(|i| mixed_event(i, tall)).collect()
}

fn parse_idx(txt: &str) -> Option<usize> {
    let p = txt.find("RET-")?;
    let digits: String = txt[p + 4..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn first_visible(ws: &Ws) -> Option<(usize, f32)> {
    let a = ws.group_chats.active_room.as_ref()?;
    let vp = a.scroll.handle().bounds();
    a.selection
        .debug_block_bounds()
        .into_iter()
        .filter(|(_, _, b)| b.bottom() > vp.top() + px(1.0) && b.top() < vp.bottom())
        .filter_map(|(_, txt, b)| Some((parse_idx(&txt)?, design(b.top() - vp.top()))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

fn idx_y(ws: &Ws, idx: usize) -> Option<f32> {
    let a = ws.group_chats.active_room.as_ref()?;
    let vp = a.scroll.handle().bounds();
    a.selection
        .debug_block_bounds()
        .into_iter()
        .find(|(_, txt, _)| parse_idx(txt) == Some(idx))
        .map(|(_, _, b)| design(b.top() - vp.top()))
}

fn gap_and_fol(ws: &Ws) -> (f32, bool, f32, f32) {
    let a = ws.group_chats.active_room.as_ref().unwrap();
    let max_y = design(a.scroll.handle().max_offset().y);
    let off_y = design(a.scroll.handle().offset().y);
    (max_y + off_y, a.scroll.saved_offset().1, off_y, max_y)
}

fn open_and_seed(
    cx: &mut TestAppContext,
    events: &[CanonicalRoomEvent],
    w: f32,
    h: f32,
) -> (WindowHandle<Ws>, VisualTestContext, String) {
    scale::set_interface_scale(1.0);
    scale::set_chat_text_percent(DEFAULT_CHAT_TEXT_PERCENT);
    let vals: Vec<Value> = events
        .iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), Value::Array(vals));
    vcx.simulate_window_resize(win.into(), size(px(w), px(h)));
    win.update(&mut vcx, |ws, _, cx| {
        ws.shell.sidebar_open = false;
        cx.notify();
    })
    .unwrap();
    for _ in 0..3 {
        draw(win, &mut vcx);
    }
    let key = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .room_key
                .clone()
        })
        .unwrap();
    (win, vcx, key)
}

fn scroll_to_40_pct(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) -> (usize, f32) {
    upd(win, vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        let max_y = design(a.scroll.handle().max_offset().y);
        assert!(max_y > 200.0, "expected scrollable room, got max_y={max_y}");
        a.scroll.restore_offset(px(-(max_y * 0.40).round()), false);
        cx.notify();
    });
    for _ in 0..3 {
        draw(win, vcx);
    }
    win.read_with(vcx, |ws, _| first_visible(ws))
        .unwrap()
        .expect("expected a visible message at 40%")
}

fn leave_and_reopen_empty(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    key: &str,
    new_size: Option<(f32, f32)>,
) {
    upd(win, vcx, |ws, cx| {
        assert!(close_active_room_silent(ws, cx));
        cx.notify();
    });
    draw(win, vcx);
    if let Some((w, h)) = new_size {
        vcx.simulate_window_resize(win.into(), size(px(w), px(h)));
        draw(win, vcx);
    }
    win.update(vcx, |ws, w, cx| {
        open_room_by_key(ws, key, Some(w), cx);
        let active = ws.group_chats.active_room.as_mut().unwrap();
        let members = [member("ada", "Ada"), member("linus", "Linus")];
        let r = json!({ "room_id": "r1", "name": "Ops", "members": members });
        active.room = Some(serde_json::from_value(r).unwrap());
        active.state_meta.loaded = true;
        active.state_meta.pushes = true;
        active.state_flight.reset();
        active.log_flight.reset();
        active.read_again = false;
        active.last_poll_at = Some(std::time::Instant::now());
        active.loading = true;
        cx.notify();
    })
    .unwrap();
    // Draw the empty loading frame (simulates returning before groups.log replies).
    draw(win, vcx);
}

fn feed_events(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    events: Vec<CanonicalRoomEvent>,
    loading: bool,
) {
    upd(win, vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.events = events;
        a.last_seq = a.events.last().map_or(0, |e| e.seq);
        a.loading = loading;
        cx.notify();
    });
}

fn assert_restored(
    win: WindowHandle<Ws>,
    vcx: &mut VisualTestContext,
    label: &str,
    want_idx: usize,
    want_y: f32,
    tol_px: f32,
) {
    let f1 = win.read_with(vcx, |ws, _| first_visible(ws)).unwrap();
    let f1_ay = win.read_with(vcx, |ws, _| idx_y(ws, want_idx)).unwrap();
    let (g1, fol1, off1, max1) = win.read_with(vcx, |ws, _| gap_and_fol(ws)).unwrap();
    println!(
        "RRET {label} f1: want=({want_idx},{want_y:.1}) got={f1:?} ay={f1_ay:?} fol={fol1} off={off1:.1} max={max1:.1} gap={g1:.1}"
    );
    assert!(
        !fol1,
        "{label} f1: saved_offset().1 flipped to following=true (off={off1}, max={max1})"
    );
    let ay1 = f1_ay.unwrap_or_else(|| {
        panic!("{label} f1: anchor RET-{want_idx:04} not visible; got first={f1:?}")
    });
    assert!(
        (ay1 - want_y).abs() <= tol_px,
        "{label} f1: RET-{want_idx:04} drifted from {want_y:.1} to {ay1:.1} (tol {tol_px})"
    );

    for _ in 0..3 {
        draw(win, vcx);
    }
    let fs = win.read_with(vcx, |ws, _| first_visible(ws)).unwrap();
    let fs_ay = win.read_with(vcx, |ws, _| idx_y(ws, want_idx)).unwrap();
    let (_, fols, offs, maxs) = win.read_with(vcx, |ws, _| gap_and_fol(ws)).unwrap();
    println!(
        "RRET {label} settled: want=({want_idx},{want_y:.1}) got={fs:?} ay={fs_ay:?} fol={fols} off={offs:.1} max={maxs:.1}"
    );
    assert!(!fols, "{label} settled: flipped to following=true");
    let ays = fs_ay.unwrap_or_else(|| {
        panic!("{label} settled: anchor RET-{want_idx:04} vanished; got first={fs:?}")
    });
    assert!(
        (ays - want_y).abs() <= tol_px,
        "{label} settled: RET-{want_idx:04} drifted from {want_y:.1} to {ays:.1}"
    );
}

fn assert_at_end(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, label: &str, last_idx: usize) {
    let (g1, fol1, off1, max1) = win.read_with(vcx, |ws, _| gap_and_fol(ws)).unwrap();
    let vis1 = win.read_with(vcx, |ws, _| idx_y(ws, last_idx)).unwrap();
    println!(
        "RRET {label} end f1: last={last_idx} vis={vis1:?} fol={fol1} off={off1:.1} max={max1:.1} gap={g1:.1}"
    );
    assert!(fol1, "{label} f1: expected following=true");
    assert!(g1.abs() <= 1.0, "{label} f1: expected gap<=1, got {g1}");
    assert!(
        vis1.is_some(),
        "{label} f1: newest RET-{last_idx:04} not visible"
    );
    for _ in 0..2 {
        draw(win, vcx);
    }
    let (gs, fols, _, _) = win.read_with(vcx, |ws, _| gap_and_fol(ws)).unwrap();
    assert!(
        fols && gs.abs() <= 1.0,
        "{label} settled: fol={fols} gap={gs}"
    );
}

#[gpui::test]
fn room_rollover_retains_reading_position_and_selection(cx: &mut TestAppContext) {
    use super::activity_tests::{push, state};
    use super::attachments::tests::{drain, reply};
    use gpui::{ClipboardItem, Modifiers, MouseButton, point};
    let _live = Live::on();
    let driver = json!({ "running": true });
    let (win, mut vcx, mut rx) = room(cx, driver.clone(), json!([]));
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    let _ = drain(&mut rx);
    let mut load = |vcx: &mut VisualTestContext, from: usize, to: usize| {
        push(vcx, win, &format!("arrival-{to}"), true);
        reply(
            vcx,
            drain(&mut rx)[0].0,
            Ok(state(driver.clone(), to as u64)),
        );
        for start in (from..to).step_by(200) {
            let calls = drain(&mut rx);
            assert_eq!(calls[0].1, "groups.log");
            assert_eq!(calls[0].2["since_seq"], start);
            let end = (start + 200).min(to);
            let events: Vec<_> = (start..end).map(|i| mixed_event(i, false)).collect();
            reply(
                vcx,
                calls[0].0,
                Ok(json!({"events":events,"has_more":end < to})),
            );
        }
        draw(win, vcx);
        win.read_with(vcx, |ws, _| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            assert_eq!(r.events.len(), to.min(2000));
            assert_eq!(r.last_seq, to as u64);
        })
        .unwrap();
    };
    load(&mut vcx, 0, 2000);
    let (idx, y) = scroll_to_40_pct(win, &mut vcx);
    let none = Modifiers::none();
    let start = point(px(280.0), px(220.0));
    let end = point(px(620.0), px(480.0));
    vcx.simulate_mouse_move(start, None, none);
    vcx.simulate_mouse_down(start, MouseButton::Left, none);
    vcx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    vcx.simulate_mouse_up(end, MouseButton::Left, none);
    draw(win, &mut vcx);
    let copy = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(String::new())));
        vcx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        vcx.read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
            .unwrap_or_default()
    };
    let before = copy(&mut vcx);
    assert!(!before.is_empty());
    load(&mut vcx, 2000, 2001);
    let after = copy(&mut vcx);
    println!("rollover copied {} -> {}", before.len(), after.len());
    assert_restored(win, &mut vcx, "rollover", idx, y, 2.0);
    assert_eq!(before, after);
}

#[gpui::test]
fn room_return_preserves_reading_position_250_and_2000(cx: &mut TestAppContext) {
    let _live = Live::on();
    for count in [250usize, 2000] {
        let events = make_events(count, false);
        let (win, mut vcx, key) = open_and_seed(cx, &events, 1200.0, 800.0);
        let (want_idx, want_y) = scroll_to_40_pct(win, &mut vcx);
        leave_and_reopen_empty(win, &mut vcx, &key, None);
        // Even while loading (max_offset == 0), saved_offset().1 must stay false.
        let (_, fol_empty, _, _) = win.read_with(&vcx, |ws, _| gap_and_fol(ws)).unwrap();
        assert!(
            !fol_empty,
            "count={count}: saved_offset().1 became true on empty loading frame"
        );
        feed_events(win, &mut vcx, events.clone(), false);
        draw(win, &mut vcx);
        assert_restored(win, &mut vcx, &format!("n{count}"), want_idx, want_y, 1.0);
        // Leaving at the end of a long room also returns to the end (with gap 0).
        upd(win, &mut vcx, |ws, cx| {
            ws.group_chats.active_room.as_ref().unwrap().scroll.to_end();
            cx.notify();
        });
        draw(win, &mut vcx);
        leave_and_reopen_empty(win, &mut vcx, &key, None);
        feed_events(win, &mut vcx, events.clone(), false);
        draw(win, &mut vcx);
        assert_at_end(win, &mut vcx, &format!("end_n{count}"), count - 1);
    }
}

#[gpui::test]
fn room_return_two_part_arrival_and_new_messages(cx: &mut TestAppContext) {
    let _live = Live::on();
    let events = make_events(250, false);
    let (win, mut vcx, key) = open_and_seed(cx, &events, 1200.0, 800.0);
    let (want_idx, want_y) = scroll_to_40_pct(win, &mut vcx);
    let before_cut = want_idx.saturating_sub(20).max(10);
    let after_cut = (want_idx + 20).min(240);

    // (a) Part 1 stops before anchor, part 2 completes.
    leave_and_reopen_empty(win, &mut vcx, &key, None);
    feed_events(win, &mut vcx, events[..before_cut].to_vec(), true);
    draw(win, &mut vcx);
    feed_events(win, &mut vcx, events.clone(), false);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "2part_prefix_before", want_idx, want_y, 1.0);

    // (b) Part 1 is tail only (after anchor), part 2 prepends older events.
    leave_and_reopen_empty(win, &mut vcx, &key, None);
    feed_events(win, &mut vcx, events[after_cut..].to_vec(), true);
    draw(win, &mut vcx);
    feed_events(win, &mut vcx, events.clone(), false);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "2part_tail_first", want_idx, want_y, 1.0);

    // (c) Part 1 already covers anchor, part 2 appends the rest.
    leave_and_reopen_empty(win, &mut vcx, &key, None);
    feed_events(win, &mut vcx, events[..after_cut].to_vec(), true);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "2part_covers_p1", want_idx, want_y, 1.0);
    feed_events(win, &mut vcx, events.clone(), false);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "2part_covers_p2", want_idx, want_y, 1.0);

    // (d) New messages arrived while away.
    let more = make_events(270, false);
    leave_and_reopen_empty(win, &mut vcx, &key, None);
    feed_events(win, &mut vcx, more, false);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "new_msgs_270", want_idx, want_y, 1.0);
}

#[gpui::test]
fn room_return_width_change_under_32_and_end(cx: &mut TestAppContext) {
    let _live = Live::on();
    // (a) Width changed while away (250 messages, 1200 -> 600 so STAGE_MAX_W 768 shrinks).
    let events = make_events(250, false);
    let (win, mut vcx, key) = open_and_seed(cx, &events, 1200.0, 800.0);
    let (want_idx, want_y) = scroll_to_40_pct(win, &mut vcx);
    leave_and_reopen_empty(win, &mut vcx, &key, Some((600.0, 800.0)));
    feed_events(win, &mut vcx, events.clone(), false);
    draw(win, &mut vcx);
    assert_restored(win, &mut vcx, "width_1200->600", want_idx, want_y, 1.0);

    // (b) Under 32 messages (20 tall messages overflowing 500px height).
    let small = make_events(20, true);
    let (win2, mut vcx2, key2) = open_and_seed(cx, &small, 1200.0, 500.0);
    let (s_idx, s_y) = scroll_to_40_pct(win2, &mut vcx2);
    leave_and_reopen_empty(win2, &mut vcx2, &key2, None);
    feed_events(win2, &mut vcx2, small.clone(), false);
    draw(win2, &mut vcx2);
    assert_restored(win2, &mut vcx2, "small_20", s_idx, s_y, 1.0);

    // (b2) Leaving at the end with 20 messages and two-part arrival stays at the end.
    upd(win2, &mut vcx2, |ws, cx| {
        ws.group_chats.active_room.as_ref().unwrap().scroll.to_end();
        cx.notify();
    });
    draw(win2, &mut vcx2);
    leave_and_reopen_empty(win2, &mut vcx2, &key2, None);
    feed_events(win2, &mut vcx2, small[..10].to_vec(), true);
    draw(win2, &mut vcx2);
    feed_events(win2, &mut vcx2, small.clone(), false);
    draw(win2, &mut vcx2);
    assert_at_end(win2, &mut vcx2, "end_20_2part", 19);

    // (c) Leaving at the end stays at the end (250 with new messages).
    let (win3, mut vcx3, key3) = open_and_seed(cx, &events, 1200.0, 800.0);
    upd(win3, &mut vcx3, |ws, cx| {
        ws.group_chats.active_room.as_ref().unwrap().scroll.to_end();
        cx.notify();
    });
    draw(win3, &mut vcx3);
    let more = make_events(265, false);
    leave_and_reopen_empty(win3, &mut vcx3, &key3, None);
    feed_events(win3, &mut vcx3, more, false);
    draw(win3, &mut vcx3);
    assert_at_end(win3, &mut vcx3, "end_265", 264);

    // (d) Leaving while still loading preserves the saved reading position for the next open.
    let (win4, mut vcx4, key4) = open_and_seed(cx, &events, 1200.0, 800.0);
    let (l_idx, l_y) = scroll_to_40_pct(win4, &mut vcx4);
    leave_and_reopen_empty(win4, &mut vcx4, &key4, None);
    leave_and_reopen_empty(win4, &mut vcx4, &key4, None);
    feed_events(win4, &mut vcx4, events.clone(), false);
    draw(win4, &mut vcx4);
    assert_restored(win4, &mut vcx4, "leave_while_loading", l_idx, l_y, 1.0);

    // (f) After returning to 40%, calling to_end() re-pins to bottom normally.
    upd(win4, &mut vcx4, |ws, cx| {
        ws.group_chats.active_room.as_ref().unwrap().scroll.to_end();
        cx.notify();
    });
    draw(win4, &mut vcx4);
    assert_at_end(win4, &mut vcx4, "to_end_after_return", 249);
}
