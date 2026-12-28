//! Mounted GPUI tests for Point 1 (windowed group-chat history & cached selection projection).

use gpui::{
    KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::{Value, json};
use wings_protocol::groups_room::CanonicalRoomEvent;
use wings_ui::work;

use super::attachments::tests::upd;
use super::parity_tests::{Live, draw, room};
use crate::workspace::WingsWorkspace as Ws;

#[path = "group_chat_int14_s7_tests.rs"]
mod int14_s7_tests;

fn ev(seq: u64) -> Value {
    let text = format!("room-row-{seq:04} unique-body-text");
    if seq % 2 == 1 {
        json!({
            "seq": seq,
            "event_id": format!("e{seq}"),
            "room_id": "r1",
            "kind": "message.user",
            "actor": { "kind": "user", "id": "u1" },
            "payload": { "text": text }
        })
    } else {
        json!({
            "seq": seq,
            "event_id": format!("e{seq}"),
            "room_id": "r1",
            "kind": "message.member",
            "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": text }
        })
    }
}

fn primary_key(win: WindowHandle<Ws>, vcx: &mut VisualTestContext, key: &str) {
    let modifiers = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Default::default()
        }
    };
    win.update(vcx, |ws, w, cx| {
        let ev = KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        };
        ws.handle_key_down(&ev, w, cx);
    })
    .unwrap();
    vcx.run_until_parked();
}

#[gpui::test]
fn point1_long_room_is_windowed_and_selection_projection_is_cached(cx: &mut TestAppContext) {
    let _live = Live::on();
    let events: Vec<Value> = (1..=300u64).map(ev).collect();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), Value::Array(events));
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(720.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    // Let the initial guess -> measured height settle before measuring idle typing ticks.
    draw(win, &mut vcx);

    // 1. Typing clock must not rebuild message rows.
    let w0 = work::so_far();
    for _ in 0..3 {
        upd(win, &mut vcx, |ws, cx| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .typing
                .update(cx, |p, cx| p.invalidate(cx));
        });
        vcx.run_until_parked();
    }
    let w1 = work::so_far();
    assert_eq!(
        w1.rows_built - w0.rows_built,
        0,
        "typing clock must not rebuild history rows"
    );

    // 2. Arriving message builds only a visible window (not all 301 rows) and projects O(1).
    let next_ev: CanonicalRoomEvent = serde_json::from_value(ev(301)).unwrap();
    let w0 = work::so_far();
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.events.push(next_ev);
        a.last_seq = 301;
        cx.notify();
    });
    draw(win, &mut vcx);
    let w1 = work::so_far();
    assert!(
        w1.rows_built - w0.rows_built < 120,
        "expected windowed row build on arrive1, got {}",
        w1.rows_built - w0.rows_built
    );
    assert!(
        w1.rows_projected - w0.rows_projected <= 1,
        "expected incremental projection (<=1) on arrive1, got {}",
        w1.rows_projected - w0.rows_projected
    );

    // 3. Dragging 6 moves must not re-project all 301 events per frame or rebuild all rows.
    let start = point(px(260.0), px(220.0));
    let none = Modifiers::none();
    vcx.simulate_mouse_move(start, None, none);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: none,
        click_count: 1,
        first_mouse: false,
    });
    vcx.run_until_parked();
    let w0 = work::so_far();
    for step in 1..=6 {
        vcx.simulate_mouse_move(
            point(
                px(280.0 + step as f32 * 30.0),
                px(220.0 + step as f32 * 32.0),
            ),
            Some(MouseButton::Left),
            none,
        );
        vcx.refresh().unwrap();
        vcx.run_until_parked();
    }
    let w1 = work::so_far();
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(460.0), px(412.0)),
        modifiers: none,
        click_count: 1,
    });
    vcx.run_until_parked();
    assert_eq!(
        w1.rows_projected - w0.rows_projected,
        0,
        "dragging selection must not re-project unchanged events"
    );
    assert!(
        w1.rows_built - w0.rows_built < 500,
        "dragging 6 moves in a 301-row room must stay windowed, built {}",
        w1.rows_built - w0.rows_built
    );

    // 4. Select All + Copy reuses the cached projection (0 newly projected rows) and copies all 301.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    win.update(&mut vcx, |ws, w, cx| w.focus(&ws.focus, cx))
        .unwrap();
    let w0 = work::so_far();
    primary_key(win, &mut vcx, "a");
    primary_key(win, &mut vcx, "c");
    let w1 = work::so_far();
    assert_eq!(
        w1.rows_projected - w0.rows_projected,
        0,
        "select all + copy must reuse cached projection"
    );
    let clip = vcx
        .read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert!(
        clip.contains("room-row-0001") && clip.contains("room-row-0301"),
        "select all + copy must include first and last off-window rows (len={})",
        clip.len()
    );

    // 5. Find stays off in rooms (Cmd/Ctrl+F does not open transcript find bar).
    primary_key(win, &mut vcx, "f");
    win.read_with(&vcx, |ws, _| {
        assert!(
            !ws.workspace.transcript.find.open,
            "find must stay off in rooms"
        );
    })
    .unwrap();
}

#[gpui::test]
fn point1_selection_survives_prepend_and_append_and_tail_cards_stay_mounted(
    cx: &mut TestAppContext,
) {
    let _live = Live::on();
    let events: Vec<Value> = (11..=110u64).map(ev).collect();
    let driver = json!({
        "running": false,
        "pending_actions": [{
            "kind": "approval",
            "member_id": "ada",
            "task_id": "t-1",
            "execution_generation": 1,
            "request_id": "req-1"
        }]
    });
    let (win, mut vcx, _rx) = room(cx, driver, Value::Array(events));
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(720.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        ws.group_chats.active_room.as_mut().unwrap().discard =
            Some(wings_protocol::groups_room::CanonicalPendingAction {
                kind: "approval".into(),
                member_id: "ada".into(),
                task_id: "t-1".into(),
                execution_generation: 1,
                request_id: Some("req-1".into()),
                approval: None,
            });
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);

    // Pending approval card & discard prompt stay mounted in the tail.
    assert!(
        vcx.debug_bounds("group-room-pending-0").is_some(),
        "pending approval card must stay mounted at the end"
    );
    assert!(
        vcx.debug_bounds("group-discard-question").is_some(),
        "discard question must stay mounted at the end"
    );

    // Select a visible message, then scroll away & prepend 5 older events + append 1 newer event.
    let start = point(px(260.0), px(220.0));
    let end = point(px(560.0), px(340.0));
    let none = Modifiers::none();
    vcx.simulate_mouse_move(start, None, none);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: start,
        modifiers: none,
        click_count: 1,
        first_mouse: false,
    });
    vcx.run_until_parked();
    vcx.simulate_mouse_move(end, Some(MouseButton::Left), none);
    vcx.refresh().unwrap();
    vcx.run_until_parked();
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: end,
        modifiers: none,
        click_count: 1,
    });
    vcx.run_until_parked();
    primary_key(win, &mut vcx, "c");
    let before = vcx
        .read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert!(!before.is_empty(), "expected non-empty drag selection");

    // Prepend 5 older events (6..=10) and append 1 newer (111), then scroll to top (scrolling selection out of view).
    let older: Vec<CanonicalRoomEvent> = (6..=10u64)
        .map(|s| serde_json::from_value(ev(s)).unwrap())
        .collect();
    let newer: CanonicalRoomEvent = serde_json::from_value(ev(111)).unwrap();
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        a.events.splice(0..0, older);
        a.events.push(newer);
        a.last_seq = 111;
        a.scroll.handle().set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    });
    draw(win, &mut vcx);

    // Selection still copies the exact same text even after prepend, append, and scrolling out of view.
    primary_key(win, &mut vcx, "c");
    let after = vcx
        .read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert_eq!(
        after, before,
        "selection must survive prepend/append/scroll-out"
    );

    // Closing the room remembers scroll offset & measured heights, and reopening preserves them.
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_ref().unwrap();
        a.scroll.handle().set_offset(point(px(0.0), px(-320.0)));
        crate::workspace_mutations::group_chat_glue::close_active_room(ws, cx);
    });
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.group_chats.saved_scroll.len(), 1);
        let &(y, following) = ws.group_chats.saved_scroll.values().next().unwrap();
        assert_eq!(y, px(-320.0));
        assert!(!following);
        assert_eq!(
            ws.group_chats.saved_heights.len(),
            1,
            "measured row heights should be cached on room close"
        );
    })
    .unwrap();
}

#[gpui::test]
fn point2_drop_and_paste_enforce_limits_atomically(cx: &mut TestAppContext) {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let _live = Live::on();
    let (win, mut vcx, mut rx) = room(cx, json!({ "running": true }), json!([]));
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("wings-p2-{nonce}"));
    fs::create_dir_all(&dir).unwrap();
    let sub = dir.join("folder");
    fs::create_dir_all(&sub).unwrap();
    let ok = dir.join("ok.txt");
    fs::write(&ok, b"hello").unwrap();
    let empty = dir.join("empty.txt");
    fs::write(&empty, b"").unwrap();
    let missing = dir.join("missing.txt");
    let big = dir.join("big.bin");
    fs::File::create(&big)
        .unwrap()
        .set_len(wings_protocol::groups::attachments::MAX_ATTACHMENT_BYTES as u64 + 1)
        .unwrap();
    let half1 = dir.join("half1.bin");
    fs::File::create(&half1)
        .unwrap()
        .set_len(14_000_000)
        .unwrap();
    let half2 = dir.join("half2.bin");
    fs::File::create(&half2)
        .unwrap()
        .set_len(14_000_000)
        .unwrap();
    let mut nine = Vec::new();
    for i in 0..9 {
        let p = dir.join(format!("f{i}.txt"));
        fs::write(&p, format!("body-{i}")).unwrap();
        nine.push(p);
    }

    let rg = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats.active_room.as_ref().unwrap().room_gen
        })
        .unwrap();
    upd(win, &mut vcx, |ws, cx| {
        ws.group_chats.last_capabilities = Some(super::attachments::tests::caps(
            &[wings_protocol::groups::attachments::METHOD_GROUPS_ATTACHMENT_UPLOAD],
            None,
        ));
        cx.notify();
    });
    let _ = super::attachments::tests::drain(&mut rx);

    let cases: Vec<(&str, Vec<std::path::PathBuf>)> = vec![
        ("folder", vec![ok.clone(), sub.clone()]),
        ("empty", vec![ok.clone(), empty.clone()]),
        ("missing", vec![ok.clone(), missing.clone()]),
        ("oversize-single", vec![ok.clone(), big.clone()]),
        ("oversize-total", vec![half1.clone(), half2.clone()]),
        ("too-many-9", nine.clone()),
    ];
    for (label, batch) in cases {
        let mut accepted = true;
        upd(win, &mut vcx, |ws, cx| {
            accepted = super::attachments::drop_paths(ws, rg, batch.clone(), cx);
        });
        vcx.run_until_parked();
        let sent = super::attachments::tests::drain(&mut rx);
        assert!(!accepted, "drop {label} must be rejected synchronously");
        assert!(
            sent.is_empty(),
            "drop {label} must send 0 RPCs atomically, sent {}",
            sent.len()
        );
        // Paste path enforces the exact same atomic rejection.
        let mut paste_ok = true;
        upd(win, &mut vcx, |ws, cx| {
            paste_ok = super::attachments::stage_pasted_paths(ws, batch, cx);
        });
        vcx.run_until_parked();
        assert!(!paste_ok, "paste {label} must be rejected synchronously");
        assert!(
            super::attachments::tests::drain(&mut rx).is_empty(),
            "paste {label} must send 0 RPCs"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let link = dir.join("link.txt");
        symlink(&ok, &link).unwrap();
        let mut accepted = true;
        upd(win, &mut vcx, |ws, cx| {
            accepted = super::attachments::drop_paths(ws, rg, vec![ok.clone(), link], cx);
        });
        vcx.run_until_parked();
        assert!(!accepted, "drop symlink must be rejected synchronously");
        assert!(super::attachments::tests::drain(&mut rx).is_empty());

        let unreadable = dir.join("secret.txt");
        fs::write(&unreadable, b"nope").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&unreadable).is_err() {
            let mut accepted = true;
            upd(win, &mut vcx, |ws, cx| {
                accepted = super::attachments::drop_paths(
                    ws,
                    rg,
                    vec![ok.clone(), unreadable.clone()],
                    cx,
                );
            });
            vcx.run_until_parked();
            assert!(!accepted, "drop unreadable must be rejected synchronously");
            assert!(super::attachments::tests::drain(&mut rx).is_empty());
        }
        let _ = fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600));
    }

    // Same-batch duplicate paths deduplicate to a single upload, and dropping while in-flight
    // skips the duplicate with a clear error and sends no second RPC.
    let mut dup_ok = false;
    upd(win, &mut vcx, |ws, cx| {
        dup_ok = super::attachments::drop_paths(ws, rg, vec![ok.clone(), ok.clone()], cx);
    });
    vcx.run_until_parked();
    assert!(dup_ok, "deduplicated single valid file should enqueue");
    let up = super::attachments::tests::drain(&mut rx);
    assert_eq!(
        up.len(),
        1,
        "expected 1 upload after deduplicating [ok, ok]"
    );

    let mut dup_inflight = true;
    upd(win, &mut vcx, |ws, cx| {
        dup_inflight = super::attachments::drop_paths(ws, rg, vec![ok.clone()], cx);
    });
    vcx.run_until_parked();
    assert!(!dup_inflight, "already in-flight duplicate must be skipped");
    assert!(super::attachments::tests::drain(&mut rx).is_empty());

    let _ = fs::remove_dir_all(&dir);
}

fn mixed_ev(seq: u64, dense_every: u64) -> Value {
    let text = if seq.is_multiple_of(dense_every) {
        let mut s = format!("RMK-{seq:04} summary.\n\nDetails for row {seq}.\n\n```rust\n");
        for line in 0..14 {
            s.push_str(&format!(
                "fn r_{seq}_{line}(x: usize) -> usize {{ x + {line} }}\n"
            ));
        }
        s.push_str("```");
        s
    } else {
        format!("RMK-{seq:04} concise room message body {seq}.")
    };
    if seq % 2 == 1 {
        json!({
            "seq": seq,
            "event_id": format!("m{seq}"),
            "room_id": "r1",
            "kind": "message.user",
            "actor": { "kind": "user", "id": "u1" },
            "payload": { "text": text }
        })
    } else {
        json!({
            "seq": seq,
            "event_id": format!("m{seq}"),
            "room_id": "r1",
            "kind": "message.member",
            "actor": { "kind": "member", "member_id": "ada" },
            "payload": { "text": text }
        })
    }
}

fn visible_rmk_blocks(ws: &Ws) -> Vec<(String, f32)> {
    let Some(a) = ws.group_chats.active_room.as_ref() else {
        return Vec::new();
    };
    let vp = a.scroll.handle().bounds();
    let mut out: Vec<(String, f32)> = a
        .selection
        .debug_block_bounds()
        .into_iter()
        .filter(|(_, txt, b)| {
            txt.contains("RMK-") && b.bottom() > vp.top() && b.top() < vp.bottom()
        })
        .filter_map(|(_, txt, b)| {
            let i = txt.find("RMK-")?;
            Some((
                txt[i..txt.len().min(i + 8)].to_owned(),
                wings_ui::scale::design(b.top() - vp.top()),
            ))
        })
        .collect();
    out.sort_by(|x, y| x.1.total_cmp(&y.1));
    out
}

#[gpui::test]
fn point1_threshold_31_32_33_keeps_reading_position_and_selection(cx: &mut TestAppContext) {
    let _live = Live::on();
    for start_n in [31u64, 32, 33] {
        let events: Vec<Value> = (1..=start_n).map(|s| mixed_ev(s, 4)).collect();
        let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), Value::Array(events));
        vcx.simulate_window_resize(win.into(), size(px(1200.0), px(720.0)));
        win.update(&mut vcx, |ws, w, cx| {
            ws.shell.sidebar_open = false;
            w.focus(&ws.focus, cx);
            cx.notify();
        })
        .unwrap();
        draw(win, &mut vcx);
        draw(win, &mut vcx);
        draw(win, &mut vcx);

        // Starts pinned at bottom with zero trailing gap.
        win.read_with(&vcx, |ws, _| {
            let a = ws.group_chats.active_room.as_ref().unwrap();
            let gap = wings_ui::scale::design(
                a.scroll.handle().max_offset().y + a.scroll.handle().offset().y,
            );
            assert!(
                a.scroll.is_following() && gap.abs() <= 0.5,
                "n={start_n}: gap={gap}"
            );
        })
        .unwrap();

        // Scroll mid-room (not following) and drag an active selection.
        let max_y = win
            .read_with(&vcx, |ws, _| {
                wings_ui::scale::design(
                    ws.group_chats
                        .active_room
                        .as_ref()
                        .unwrap()
                        .scroll
                        .handle()
                        .max_offset()
                        .y,
                )
            })
            .unwrap();
        upd(win, &mut vcx, |ws, cx| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .handle()
                .set_offset(point(px(0.0), px(-(max_y * 0.35).round())));
            cx.notify();
        });
        draw(win, &mut vcx);
        draw(win, &mut vcx);
        let none = Modifiers::none();
        vcx.simulate_mouse_move(point(px(280.0), px(220.0)), None, none);
        vcx.simulate_mouse_down(point(px(280.0), px(220.0)), MouseButton::Left, none);
        vcx.simulate_mouse_move(point(px(620.0), px(380.0)), Some(MouseButton::Left), none);
        vcx.simulate_mouse_up(point(px(620.0), px(380.0)), MouseButton::Left, none);
        draw(win, &mut vcx);

        let (anc, ay0, sel0) = win
            .read_with(&vcx, |ws, _| {
                let (tag, y) = visible_rmk_blocks(ws).into_iter().next().expect("anchor");
                let a = ws.group_chats.active_room.as_ref().unwrap();
                let sel =
                    super::history::with_selection_messages(a, |m| a.selection.selected_text(m));
                assert!(!sel.is_empty(), "n={start_n}: expected active selection");
                (tag, y, sel)
            })
            .unwrap();

        let next: CanonicalRoomEvent = serde_json::from_value(mixed_ev(start_n + 1, 4)).unwrap();
        upd(win, &mut vcx, |ws, cx| {
            let a = ws.group_chats.active_room.as_mut().unwrap();
            a.events.push(next);
            a.last_seq = start_n + 1;
            cx.notify();
        });
        for _ in 0..3 {
            draw(win, &mut vcx);
        }
        win.read_with(&vcx, |ws, _| {
            let (_, ay1) = visible_rmk_blocks(ws)
                .into_iter()
                .find(|(t, _)| *t == anc)
                .unwrap_or_else(|| {
                    panic!(
                        "n={start_n}->{}: anchor {anc} jumped out of view",
                        start_n + 1
                    )
                });
            assert!((ay1 - ay0).abs() <= 0.5, "n={start_n}: ay0={ay0} ay1={ay1}");
            let a = ws.group_chats.active_room.as_ref().unwrap();
            assert!(
                !a.scroll.is_following(),
                "n={start_n}: must not snap to bottom"
            );
            let sel1 = super::history::with_selection_messages(a, |m| a.selection.selected_text(m));
            assert_eq!(sel0, sel1, "n={start_n}: active selection changed");
        })
        .unwrap();
    }
}

#[gpui::test]
fn point1_prepend_older_page_keeps_anchor_and_bounded_rows(cx: &mut TestAppContext) {
    let _live = Live::on();
    let tail: Vec<Value> = (201..=500u64).map(|s| mixed_ev(s, 8)).collect();
    let (win, mut vcx, _rx) = room(cx, json!({ "running": true }), Value::Array(tail));
    vcx.simulate_window_resize(win.into(), size(px(1200.0), px(800.0)));
    win.update(&mut vcx, |ws, w, cx| {
        ws.shell.sidebar_open = false;
        w.focus(&ws.focus, cx);
        cx.notify();
    })
    .unwrap();
    draw(win, &mut vcx);
    draw(win, &mut vcx);
    upd(win, &mut vcx, |ws, cx| {
        ws.group_chats
            .active_room
            .as_ref()
            .unwrap()
            .scroll
            .handle()
            .set_offset(point(px(0.0), px(-600.0)));
        cx.notify();
    });
    draw(win, &mut vcx);
    draw(win, &mut vcx);
    draw(win, &mut vcx);

    let (anc, ay0) = win
        .read_with(&vcx, |ws, _| {
            visible_rmk_blocks(ws).into_iter().next().expect("anchor")
        })
        .unwrap();
    let older: Vec<CanonicalRoomEvent> = (1..=200u64)
        .map(|s| serde_json::from_value(mixed_ev(s, 8)).unwrap())
        .collect();
    let w0 = work::so_far();
    upd(win, &mut vcx, |ws, cx| {
        let a = ws.group_chats.active_room.as_mut().unwrap();
        let mut merged = older;
        merged.append(&mut a.events);
        a.events = merged;
        cx.notify();
    });
    for _ in 0..3 {
        draw(win, &mut vcx);
    }
    let built = work::so_far().rows_built - w0.rows_built;
    win.read_with(&vcx, |ws, _| {
        let (_, ay1) = visible_rmk_blocks(ws)
            .into_iter()
            .find(|(t, _)| *t == anc)
            .unwrap_or_else(|| panic!("prepend dropped anchor {anc}"));
        assert!(
            (ay1 - ay0).abs() <= 0.5,
            "prepend jumped: ay0={ay0} ay1={ay1}"
        );
    })
    .unwrap();
    assert!(
        built < 60,
        "prepend must stay bounded, built {built} rows for 500 events"
    );
}
