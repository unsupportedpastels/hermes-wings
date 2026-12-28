//! Mounted seam tests where `roomdict` meets `roomperf2` (windowed long rooms,
//! remembered scroll/heights on close+reopen, and atomic dropped-file checks/uploads).

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::json;
use wings_protocol::api::Command;
use wings_protocol::groups::attachments::METHOD_GROUPS_ATTACHMENT_UPLOAD;
use wings_protocol::groups_room::CanonicalRoomEvent;

use super::{
    WorkerOutcome, click_sel, finish_transcription, gc, open_room, room_draft, setup_env,
    spawn_window, toggle_voice,
};
use crate::workspace::WingsWorkspace as Ws;

fn draw(win: &WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    let _ = win.update(vcx, |_, _, cx| cx.notify());
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

fn make_events(count: u64) -> Vec<CanonicalRoomEvent> {
    (1..=count)
        .map(|seq| {
            let text = format!("windowed-room-row-{seq:04} body line for seam test");
            let val = if seq % 2 == 1 {
                json!({
                    "seq": seq,
                    "event_id": format!("ev-{seq}"),
                    "room_id": "r1",
                    "kind": "message.user",
                    "actor": { "kind": "user", "id": "u1" },
                    "payload": { "text": text }
                })
            } else {
                json!({
                    "seq": seq,
                    "event_id": format!("ev-{seq}"),
                    "room_id": "r1",
                    "kind": "message.member",
                    "actor": { "kind": "member", "member_id": "ada" },
                    "payload": { "text": text }
                })
            };
            serde_json::from_value(val).unwrap()
        })
        .collect()
}

fn populate_long_room(win: &WindowHandle<Ws>, vcx: &mut VisualTestContext, count: u64) {
    let events = make_events(count);
    let _ = win.update(vcx, |ws, _, cx| {
        ws.shell.sidebar_open = false;
        let r = ws.group_chats.active_room.as_mut().unwrap();
        r.events = events;
        r.last_seq = count;
        r.loading = false;
        cx.notify();
    });
    vcx.simulate_window_resize((*win).into(), size(px(1200.0), px(720.0)));
    draw(win, vcx);
    draw(win, vcx);
}

fn primary_key(win: &WindowHandle<Ws>, vcx: &mut VisualTestContext, key: &str) {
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
    let _ = win.update(vcx, |ws, w, cx| {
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
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn long_windowed_room_dictation_keeps_reading_position_and_selection(cx: &mut TestAppContext) {
    let (io, _rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");
    populate_long_room(&win, &mut vcx, 250);

    // Scroll up into the middle of the windowed room and verify we are not following the tail.
    let target_y = win
        .update(&mut vcx, |ws, _, cx| {
            let r = ws.group_chats.active_room.as_mut().unwrap();
            let max_y = f32::from(r.scroll.handle().max_offset().y);
            assert!(
                max_y > 800.0,
                "expected scrollable long room, max_y={max_y}"
            );
            let mid = px(-(max_y * 0.45));
            r.scroll.restore_offset(mid, false);
            cx.notify();
            mid
        })
        .unwrap();
    draw(&win, &mut vcx);
    let (y_before, following_before) = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .saved_offset()
        })
        .unwrap();
    assert!(
        !following_before,
        "room should be scrolled up before dictation"
    );
    assert!(
        (f32::from(y_before) - f32::from(target_y)).abs() <= 200.0,
        "expected mid-room offset near {target_y:?}, got {y_before:?}"
    );

    // Select text via pointer drag in the visible window (and confirm non-empty copy).
    let p0 = point(px(260.0), px(200.0));
    let p1 = point(px(520.0), px(340.0));
    let none = Modifiers::none();
    vcx.simulate_mouse_move(p0, None, none);
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: p0,
        modifiers: none,
        click_count: 1,
        first_mouse: false,
    });
    vcx.run_until_parked();
    vcx.simulate_mouse_move(p1, Some(MouseButton::Left), none);
    draw(&win, &mut vcx);
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: p1,
        modifiers: none,
        click_count: 1,
    });
    vcx.run_until_parked();
    let has_sel_before = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .selection
                .has_selection()
        })
        .unwrap();
    assert!(has_sel_before, "drag must create an active selection");
    let _ = win.update(&mut vcx, |ws, w, cx| w.focus(&ws.focus, cx));
    primary_key(&win, &mut vcx, "c");
    let clip_before = vcx
        .read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert!(!clip_before.trim().is_empty());

    // Start dictation, render the strip, feed live audio & words, stop, and deliver transcript.
    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    io.push_audio(0, 3200);
    draw(&win, &mut vcx);
    assert!(vcx.debug_bounds("room-dictation-stop").is_some());

    // Mid-dictation: reading position and active selection remain intact.
    let (y_mid, following_mid) = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .saved_offset()
        })
        .unwrap();
    assert!(
        !following_mid,
        "mounting dictation strip must not jump to tail"
    );
    assert!(
        (f32::from(y_mid) - f32::from(y_before)).abs() <= 2.0,
        "scroll shifted when dictation strip mounted: before={y_before:?} mid={y_mid:?}"
    );

    click_sel(&mut vcx, "room-dictation-stop");
    let (_, done) = io.take_clip();
    let _ = done.try_send(WorkerOutcome::Done(Ok("spoken note".into())));
    draw(&win, &mut vcx);

    assert_eq!(room_draft(&win, &vcx), "spoken note");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
        let r = ws.group_chats.active_room.as_ref().unwrap();
        let (y_after, following_after) = r.scroll.saved_offset();
        assert!(
            !following_after,
            "delivering transcript must not jump to tail"
        );
        assert!(
            (f32::from(y_after) - f32::from(y_before)).abs() <= 2.0,
            "scroll shifted after transcript: before={y_before:?} after={y_after:?}"
        );
        assert!(
            r.selection.has_selection(),
            "active transcript selection must survive dictation"
        );
    })
    .unwrap();
    let _ = win.update(&mut vcx, |ws, w, cx| w.focus(&ws.focus, cx));
    vcx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new())));
    primary_key(&win, &mut vcx, "c");
    let clip_after = vcx
        .read(|cx| cx.read_from_clipboard().and_then(|c| c.text()))
        .unwrap_or_default();
    assert_eq!(clip_after, clip_before, "selected text must stay unchanged");
}

#[gpui::test]
fn reopened_remembered_room_rejects_late_words_while_restoring_scroll(cx: &mut TestAppContext) {
    let (io, _rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");
    populate_long_room(&win, &mut vcx, 250);

    // Scroll mid-room and start dictating.
    let _ = win.update(&mut vcx, |ws, _, cx| {
        let r = ws.group_chats.active_room.as_mut().unwrap();
        let max_y = f32::from(r.scroll.handle().max_offset().y);
        r.scroll.restore_offset(px(-(max_y * 0.4)), false);
        cx.notify();
    });
    draw(&win, &mut vcx);
    let (saved_y, saved_following) = win
        .read_with(&vcx, |ws, _| {
            ws.group_chats
                .active_room
                .as_ref()
                .unwrap()
                .scroll
                .saved_offset()
        })
        .unwrap();
    assert!(!saved_following);

    let (gen1, tgt1, rg1) = win
        .update(&mut vcx, |ws, _, cx| {
            toggle_voice(ws, cx);
            (
                ws.voice.generation,
                ws.voice.target.clone().unwrap(),
                ws.group_chats.active_room.as_ref().unwrap().room_gen,
            )
        })
        .unwrap();
    vcx.run_until_parked();
    io.push_audio(0, 2800);
    vcx.run_until_parked();

    // Close the room: roomperf2 remembers scroll & heights, while dictation cancels cleanly.
    let _ = win.update(&mut vcx, |ws, _, cx| {
        gc::close_active_room(ws, cx);
        assert!(ws.group_chats.active_room.is_none());
        assert!(!ws.voice.is_busy());
        assert!(
            gc::has_saved_scroll_for_test(ws, "canonical:local:team:r1"),
            "roomperf2 must remember scroll on close"
        );
    });
    vcx.run_until_parked();

    // Reopen the exact same room: roomperf2 hands the remembered scroll into `pending_scroll`.
    open_room(&win, &mut vcx, "team", "r1");
    let (rg2, pending_after_open) = win
        .read_with(&vcx, |ws, _| {
            let r = ws.group_chats.active_room.as_ref().unwrap();
            (r.room_gen, r.pending_scroll.get())
        })
        .unwrap();
    assert!(rg2 > rg1, "reopened room must get a fresh room_gen");
    assert_eq!(
        pending_after_open,
        Some((saved_y, false)),
        "roomperf2 must attach remembered scroll to the reopened room"
    );
    populate_long_room(&win, &mut vcx, 250);
    draw(&win, &mut vcx);
    win.read_with(&vcx, |ws, _| {
        let r = ws.group_chats.active_room.as_ref().unwrap();
        assert_eq!(
            r.pending_scroll.get(),
            None,
            "remembered pending_scroll must be consumed once events populate"
        );
        let (got_y, got_following) = r.scroll.saved_offset();
        assert!(
            !got_following,
            "reopened room must stay unpinned after drawing (ROOM RETURN ef15d4e0)"
        );
        assert!(
            (f32::from(got_y) - f32::from(saved_y)).abs() <= 2.0,
            "reopened room must restore its real reading position: saved={saved_y:?} got={got_y:?}"
        );
    })
    .unwrap();

    // Late transcript from the pre-close generation must be rejected and never land in the room.
    let _ = win.update(&mut vcx, |ws, _, cx| {
        ws.voice.generation = gen1;
        ws.voice.in_flight_gen = Some(gen1);
        finish_transcription(
            ws,
            gen1,
            &tgt1,
            "",
            Some(Ok("stale ghost words".into())),
            cx,
        );
    });
    vcx.run_until_parked();
    assert_eq!(room_draft(&win, &vcx), "");
    win.read_with(&vcx, |ws, _| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
    })
    .unwrap();
}

#[gpui::test]
fn dictation_strip_coexists_with_dropped_file_validation_and_upload(cx: &mut TestAppContext) {
    let (io, mut rx) = setup_env(cx);
    let (win, mut vcx) = spawn_window(cx, "team");
    open_room(&win, &mut vcx, "team", "r1");

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("wings-rd2-seam-{nonce}"));
    let sub = dir.join("folder");
    fs::create_dir_all(&sub).unwrap();
    let ok = dir.join("note.txt");
    let empty = dir.join("empty.txt");
    fs::write(&ok, b"hello attachment").unwrap();
    fs::write(&empty, b"").unwrap();

    let rg = win
        .update(&mut vcx, |ws, _, _| {
            gc::set_test_live(true);
            gc::enable_upload_for_test(ws);
            ws.group_chats.active_room.as_ref().unwrap().room_gen
        })
        .unwrap();
    while rx.try_recv().is_ok() {}

    // Start dictation and mount strip.
    let _ = win.update(&mut vcx, |ws, w, cx| {
        crate::keymap_run::run_menu(ws, "composer.dictate", w, cx);
    });
    vcx.run_until_parked();
    io.push_audio(0, 3000);
    draw(&win, &mut vcx);
    assert!(vcx.debug_bounds("room-dictation-stop").is_some());

    // Dropping an invalid batch [ok, folder] or [empty] rejects atomically without stopping dictation.
    for bad in [vec![ok.clone(), sub.clone()], vec![empty.clone()]] {
        let mut accepted = true;
        let _ = win.update(&mut vcx, |ws, _, cx| {
            accepted = gc::drop_paths_for_test(ws, rg, bad, cx);
        });
        vcx.run_until_parked();
        assert!(
            !accepted,
            "invalid drop must reject atomically while dictating"
        );
        let uploads = std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|c| matches!(c, Command::Rpc { method, .. } if method == METHOD_GROUPS_ATTACHMENT_UPLOAD))
            .count();
        assert_eq!(uploads, 0, "invalid drop must emit 0 upload RPCs");
        win.read_with(&vcx, |ws, _| {
            assert!(
                ws.voice.is_recording(),
                "invalid drop must not abort dictation"
            );
        })
        .unwrap();
    }

    // Dropping a valid file starts upload while the dictation strip remains visible and separate.
    let mut accepted = false;
    let _ = win.update(&mut vcx, |ws, _, cx| {
        accepted = gc::drop_paths_for_test(ws, rg, vec![ok.clone()], cx);
    });
    assert!(accepted, "valid drop must be accepted while dictating");
    draw(&win, &mut vcx);

    let uploads = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == METHOD_GROUPS_ATTACHMENT_UPLOAD))
        .count();
    assert_eq!(
        uploads, 1,
        "expected 1 in-flight upload RPC while dictating"
    );
    let stop_b = vcx
        .debug_bounds("room-dictation-stop")
        .expect("dictation strip must stay mounted during dropped file upload");
    let staged_b = vcx
        .debug_bounds("group-room-staged-attachments")
        .expect("staged/uploading attachment strip must mount below dictation strip");
    assert!(
        stop_b.bottom() <= staged_b.top() + px(1.0),
        "dictation strip and staged strip must not overlap: stop={stop_b:?} staged={staged_b:?}"
    );

    // Finishing dictation while the upload is in flight delivers words cleanly into the room draft.
    click_sel(&mut vcx, "room-dictation-stop");
    let (_, done) = io.take_clip();
    let _ = done.try_send(WorkerOutcome::Done(Ok("with file".into())));
    draw(&win, &mut vcx);
    assert_eq!(room_draft(&win, &vcx), "with file");
    assert!(
        vcx.debug_bounds("group-room-staged-attachments").is_some(),
        "finishing dictation must not clear the uploading file strip"
    );

    cx.update(|_| gc::set_test_live(false));
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn int14_s8_insert_block_with_dictation_held_words_and_single_mic_across_windows(
    cx: &mut TestAppContext,
) {
    use wings_shell::model::ToastTone;

    let (io, _rx) = setup_env(cx);
    let (w1, mut v1) = spawn_window(cx, "team");
    open_room(&w1, &mut v1, "team", "r1");
    populate_long_room(&w1, &mut v1, 8);

    // 1. insert_block while dictation is running (unlocked room): nothing lost or doubled,
    //    dictation keeps running, and 1:1 composer stays untouched.
    let _ = w1.update(&mut v1, |ws, _, cx| {
        ws.group_chats
            .active_room
            .as_mut()
            .unwrap()
            .journal_restored = true;
        toggle_voice(ws, cx);
    });
    v1.run_until_parked();
    io.push_audio(0, 2800);
    v1.run_until_parked();
    w1.update(&mut v1, |ws, w, cx| {
        assert!(ws.voice.is_recording());
        assert!(ws.insert_block("from-panel", w, cx));
        assert!(
            ws.voice.is_recording(),
            "insert_block must not cancel active room dictation"
        );
    })
    .unwrap();
    draw(&w1, &mut v1);
    click_sel(&mut v1, "room-dictation-stop");
    let (_, done1) = io.take_clip();
    let _ = done1.try_send(WorkerOutcome::Done(Ok("spoken words".into())));
    draw(&w1, &mut v1);
    let draft1 = room_draft(&w1, &v1);
    assert_eq!(draft1.matches("from-panel").count(), 1, "{draft1:?}");
    assert_eq!(draft1.matches("spoken words").count(), 1, "{draft1:?}");
    w1.read_with(&v1, |ws, _| {
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
    })
    .unwrap();

    // 2. While a send is in flight and words are held, insert_block refuses cleanly without
    //    dropping or doubling held_dictation or leaking into the 1:1 draft.
    w1.update(&mut v1, |ws, w, cx| {
        ws.shell.toasts.clear();
        ws.group_chats.active_room.as_mut().unwrap().sending = true;
        assert!(gc::deliver_dictation(ws, "held words", false, cx));
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().held_dictation,
            "held words"
        );
        assert!(!ws.insert_block("blocked-while-sending", w, cx));
        assert_eq!(
            ws.group_chats.active_room.as_ref().unwrap().held_dictation,
            "held words"
        );
        assert!(ws.shell.toasts.iter().any(|t| t.tone == ToastTone::Warning));
        assert_eq!(ws.workspace.composer.text, "1:1 secret");
        ws.group_chats.active_room.as_mut().unwrap().sending = false;
        ws.group_chats
            .active_room
            .as_mut()
            .unwrap()
            .held_dictation
            .clear();
    })
    .unwrap();

    // 3. One microphone across windows: starting room dictation in w2 ends w1's recording
    //    (keeping w1's words in w1) while w2 owns the microphone and gets its own words.
    let (w2, mut v2) = spawn_window(cx, "team");
    open_room(&w2, &mut v2, "team", "r2");
    populate_long_room(&w2, &mut v2, 8);
    let _ = w1.update(&mut v1, |ws, _, cx| toggle_voice(ws, cx));
    v1.run_until_parked();
    io.push_audio(1, 2800);
    v1.run_until_parked();
    assert!(w1.read_with(&v1, |ws, _| ws.voice.is_recording()).unwrap());

    let _ = w2.update(&mut v2, |ws, _, cx| toggle_voice(ws, cx));
    v2.run_until_parked();
    v1.run_until_parked();
    assert!(
        !w1.read_with(&v1, |ws, _| ws.voice.is_recording()).unwrap(),
        "w2 taking the microphone must stop w1's active recording"
    );
    assert!(
        w2.read_with(&v2, |ws, _| ws.voice.is_recording()).unwrap(),
        "w2 must now own the microphone"
    );
    let (_, w1_done) = io.take_clip();
    let _ = w1_done.try_send(WorkerOutcome::Done(Ok("from-w1-mic".into())));
    draw(&w1, &mut v1);
    io.push_audio(2, 2800);
    v2.run_until_parked();
    click_sel(&mut v2, "room-dictation-stop");
    let (_, w2_done) = io.take_clip();
    let _ = w2_done.try_send(WorkerOutcome::Done(Ok("from-w2-mic".into())));
    draw(&w2, &mut v2);
    assert!(room_draft(&w1, &v1).contains("from-w1-mic"));
    assert!(!room_draft(&w1, &v1).contains("from-w2-mic"));
    assert_eq!(room_draft(&w2, &v2), "from-w2-mic");
}
