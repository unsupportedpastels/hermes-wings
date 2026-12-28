//! Deterministic tests for [`super`] (`QA-9` Part 2 app wiring, zero wall-clock sleeps).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{Modifiers, MouseButton, ScrollHandle, TestAppContext, VisualTestContext, point, px};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;
use wings_composer::ComposerInputEvent;
use wings_protocol::api::Command;
use wings_protocol::core::queue::BusyInputMode;
use wings_protocol::core::{Client, Phase, ReplyTo, ReplyToAuthor};
use wings_transcript::model::{MessageRole, TranscriptAction, TranscriptMessage};
use wings_transcript::timeline_data::scrollbar_geometry;
use wings_ui::PortalAccent;

use super::{
    RevealController, SCROLL_REVEAL_DURATION, bind_transcript_cb, compute_active_index,
    decode_hide_timeline, message_tops, on_wheel_reveal, sync_for_render, wrap_transcript_action,
};
use crate::globals::ProtocolClientGlobal as Pcg;
use crate::prefs::prefs_aux::{HIDE_THREAD_TIMELINE_PREF_KEY, parse_hide_thread_timeline_write};
use crate::prefs::{
    HIDE_THREAD_TIMELINE_KEY, PREFS_FILE_NAME, UiPrefs, load_composer_autopredict_from, load_from,
    load_hide_thread_timeline, load_hide_thread_timeline_from, load_portal_accent_from,
    load_startup_bundle_from, save_composer_autopredict_to, save_hide_thread_timeline,
    save_hide_thread_timeline_to, save_portal_accent_to, save_to,
};
use crate::workspace::workspace_scroll::TranscriptFollowState;
use crate::workspace::workspace_scroll::tests::{
    draw_frame, edit, long_transcript_workspace, open_ws, push_msg, scroll_pos, settled_state,
    step_s1,
};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{LoadedWorkspace, RuntimeOptions, globals::register_globals, install_test_guards};

static SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wings-timeline-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn hide_thread_timeline_pref_round_trip_and_isolation_guards() {
    install_test_guards();
    assert_eq!(
        HIDE_THREAD_TIMELINE_PREF_KEY,
        "hermes.desktop.hideThreadTimeline"
    );
    assert_eq!(HIDE_THREAD_TIMELINE_KEY, "hide_thread_timeline");
    assert!(!load_hide_thread_timeline());
    assert!(!save_hide_thread_timeline(true));
    assert!(!save_hide_thread_timeline(false));

    let dir = temp_dir("pref");
    let path = dir.join(PREFS_FILE_NAME);
    assert!(!load_hide_thread_timeline_from(&path));

    let prefs = UiPrefs {
        skin: "noir".into(),
        theme_dark: Some(true),
        ..Default::default()
    };
    save_to(&path, &prefs).unwrap();
    save_portal_accent_to(&path, Some(PortalAccent::Violet)).unwrap();
    save_composer_autopredict_to(&path, false).unwrap();

    save_hide_thread_timeline_to(&path, true).unwrap();
    assert!(load_hide_thread_timeline_from(&path));
    let bundle = load_startup_bundle_from(&path);
    assert_eq!(decode_hide_timeline(&bundle.raw), Some(true));
    let raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(raw.get(HIDE_THREAD_TIMELINE_KEY), Some(&Value::Bool(true)));

    // `save_to` preserves both `true` and `false` plus all sibling auxiliary keys.
    save_to(&path, &prefs).unwrap();
    assert!(load_hide_thread_timeline_from(&path));
    assert_eq!(load_portal_accent_from(&path), Some(PortalAccent::Violet));
    assert!(!load_composer_autopredict_from(&path));
    assert_eq!(load_from(&path), prefs);

    save_hide_thread_timeline_to(&path, false).unwrap();
    assert!(!load_hide_thread_timeline_from(&path));
    save_to(&path, &prefs).unwrap();
    assert!(!load_hide_thread_timeline_from(&path));
    assert_eq!(
        decode_hide_timeline(&load_startup_bundle_from(&path).raw),
        Some(false)
    );

    // String encodings normalize to bool; null/invalid default to false.
    for (raw_val, want) in [
        (json!(true), true),
        (json!("true"), true),
        (json!(" TRUE "), true),
        (json!(false), false),
        (json!("false"), false),
        (json!(" FALSE "), false),
        (json!(null), false),
        (json!("maybe"), false),
        (json!(1), false),
    ] {
        let body = json!({ "hide_thread_timeline": raw_val });
        fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(load_hide_thread_timeline_from(&path), want, "raw={raw_val}");
    }
    fs::write(&path, br#"{"hide_thread_timeline":"true"}"#).unwrap();
    save_to(&path, &prefs).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        after.get(HIDE_THREAD_TIMELINE_KEY),
        Some(&Value::Bool(true))
    );

    fs::write(&path, br#"{"hide_thread_timeline":"maybe"}"#).unwrap();
    save_to(&path, &prefs).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(after.get(HIDE_THREAD_TIMELINE_KEY).is_none());

    // Inbound write parser: null resets to default false; invalid returns None.
    assert_eq!(parse_hide_thread_timeline_write(&json!(true)), Some(true));
    assert_eq!(
        parse_hide_thread_timeline_write(&json!(" TRUE ")),
        Some(true)
    );
    assert_eq!(parse_hide_thread_timeline_write(&json!(false)), Some(false));
    assert_eq!(
        parse_hide_thread_timeline_write(&json!("false")),
        Some(false)
    );
    assert_eq!(parse_hide_thread_timeline_write(&json!(null)), Some(false));
    assert_eq!(parse_hide_thread_timeline_write(&json!("maybe")), None);
    assert_eq!(parse_hide_thread_timeline_write(&json!(0)), None);

    #[cfg(unix)]
    {
        let target = dir.join("target.json");
        let link = dir.join("link.json");
        fs::write(&target, br#"{"hide_thread_timeline":true}"#).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(load_hide_thread_timeline_from(&target));
        assert!(!load_hide_thread_timeline_from(&link));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn jump_to_offset_disarms_pinned_and_rejects_non_finite() {
    let handle = ScrollHandle::new();
    let mut follow: TranscriptFollowState = settled_state("default:s1", 10, 0.0);
    assert!(follow.is_pinned());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!follow.jump_to_offset(&handle, bad));
        assert!(follow.is_pinned());
    }
    // `max_offset` is 0 on a detached handle; jump clamps cleanly to 0.0 (not -0.0) and unpins.
    assert!(follow.jump_to_offset(&handle, 250.0));
    assert!(!follow.is_pinned());
    assert!(!follow.is_pending_bottom());
    let off = f32::from(handle.offset().y);
    assert_eq!(off, 0.0);
    assert!(!off.is_sign_negative());
    // Subsequent growth/content delta must not re-pin or request auto-scroll.
    assert!(!step_s1(&mut follow, 11, 3, false, 0.0, 800.0));
    assert!(!follow.is_pinned());
    assert!(!follow.reconcile_post_layout(0.0, 1200.0));
    assert!(!follow.is_pinned());
}

#[test]
fn reveal_controller_epoch_cancels_on_retrigger_drag_and_reset() {
    assert_eq!(SCROLL_REVEAL_DURATION, Duration::from_millis(900));
    let mut ctrl = RevealController::default();
    assert!(!ctrl.is_revealed());
    assert_eq!(ctrl.epoch(), 0);
    assert!(!ctrl.confirm_hide(0));

    let (changed, e1) = ctrl.on_wheel();
    let e1 = e1.expect("wheel schedules hide");
    assert!(changed && ctrl.is_revealed());

    // Re-trigger invalidates `e1`.
    let (changed2, e2) = ctrl.on_wheel();
    let e2 = e2.expect("second wheel schedules hide");
    assert!(!changed2 && e2 != e1 && ctrl.is_revealed());
    assert!(!ctrl.confirm_hide(e1));
    assert!(ctrl.is_revealed());
    assert!(ctrl.confirm_hide(e2));
    assert!(!ctrl.is_revealed());
    assert!(!ctrl.confirm_hide(e2));

    // Drag cancels pending wheel timer, holds open while dragging, schedules fresh timer on end.
    let (_, e3) = ctrl.on_wheel();
    let e3 = e3.unwrap();
    let (dc, dt) = ctrl.on_drag_state(true);
    assert!(!dc && dt.is_none() && ctrl.is_revealed());
    assert!(!ctrl.confirm_hide(e3));
    assert_eq!(ctrl.on_wheel().1, None);
    let (dc2, e4) = ctrl.on_drag_state(false);
    let e4 = e4.expect("drag end schedules hide");
    assert!(!dc2 && ctrl.is_revealed());
    assert!(!ctrl.confirm_hide(e3));
    assert!(ctrl.confirm_hide(e4));
    assert!(!ctrl.is_revealed());

    // Reset clears immediately and invalidates pending epoch.
    let (_, e5) = ctrl.on_wheel();
    let e5 = e5.unwrap();
    assert!(ctrl.reset());
    assert!(!ctrl.is_revealed());
    assert!(!ctrl.confirm_hide(e5));
    assert!(!ctrl.reset());
}

#[test]
fn compute_active_index_prefers_last_entry_when_following() {
    let msgs = vec![
        TranscriptMessage {
            id: "u1".into(),
            role: MessageRole::User,
            content: "first".into(),
            ..Default::default()
        },
        TranscriptMessage {
            id: "u2".into(),
            role: MessageRole::User,
            content: "second".into(),
            ..Default::default()
        },
    ];
    let entries = wings_transcript::derive_timeline_entries(&msgs);
    let mut tops = wings_transcript::Tops::default();
    tops.insert("u1".into(), 0.0);
    tops.insert("u2".into(), 400.0);
    assert_eq!(compute_active_index(&entries, &tops, true), 1);
    assert_eq!(compute_active_index(&entries, &tops, false), 0);
    assert_eq!(compute_active_index(&[], &tops, true), 0);
}

#[gpui::test]
fn wrap_transcript_action_intercepts_jump_and_forwards_all_others(cx: &mut TestAppContext) {
    install_test_guards();
    let jumps: Rc<RefCell<Vec<String>>> = Rc::default();
    let forwarded: Rc<RefCell<Vec<TranscriptAction>>> = Rc::default();
    let (j, f) = (Rc::clone(&jumps), Rc::clone(&forwarded));
    let cb = wrap_transcript_action(
        move |id, _, _| j.borrow_mut().push(id),
        move |act, _, _| f.borrow_mut().push(act),
    );
    let win = cx.add_window(|_, cx| {
        let opts = RuntimeOptions {
            fixture_mode: true,
            ..Default::default()
        };
        register_globals(cx, opts.clone(), None);
        crate::WingsWorkspace::from_loaded(
            LoadedWorkspace::empty(None),
            ConnectionMode::Fixture,
            opts,
            cx,
        )
    });
    let others = vec![
        TranscriptAction::ScrollToBottom,
        TranscriptAction::CopyCode("let x = 1;".into()),
        TranscriptAction::ToggleTool("t-1".into()),
        TranscriptAction::ToggleReasoning("m-1".into()),
        TranscriptAction::OpenUrl("https://example.com".into()),
        TranscriptAction::ClearHover,
        TranscriptAction::BranchFrom("m-2".into()),
        TranscriptAction::OpenSession("child-1".into()),
        TranscriptAction::JumpToReply("r-1".into()),
    ];
    win.update(cx, |_, window, cx| {
        cb(TranscriptAction::JumpToMessage("m-4".into()), window, cx);
        for act in &others {
            cb(act.clone(), window, cx);
        }
    })
    .unwrap();
    assert_eq!(*jumps.borrow(), vec!["m-4".to_owned()]);
    assert_eq!(*forwarded.borrow(), others);
}

#[gpui::test]
fn workspace_timeline_mounts_jumps_reveals_hides_and_preserves_dock(cx: &mut TestAppContext) {
    install_test_guards();
    let live_ws = long_transcript_workspace("live-1", 24);
    let (w, mut v) = open_ws(live_ws, ConnectionMode::Connected, (1200.0, 600.0), cx);
    draw_frame(&mut v);
    draw_frame(&mut v);

    let (m0, o0) = scroll_pos(&w, &v);
    assert!(m0 > px(200.0) && o0 == -m0, "settled at bottom");

    // Resting overlays have opacity 0.0, remain mounted, and dock height (stage.children[1]) works.
    let (sb_op, sb_rev, tl_rev, tl_vis, dock_h, has_m0) = w
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            (
                tr.scrollbar.thumb_opacity(),
                tr.scrollbar.is_revealed(),
                tr.timeline.is_revealed(),
                tr.timeline.is_visible(),
                ws.transcript_follow.dock_height_cell().get().0,
                message_tops(ws).borrow().contains_key("m-0"),
            )
        })
        .unwrap();
    assert_eq!((sb_op, sb_rev, tl_rev, tl_vis), (0.0, false, false, false));
    assert!(dock_h > 0.0, "stage.children[1] dock height={dock_h}");
    assert!(has_m0, "MessageTops populated for m-0");
    assert!(v.debug_bounds("portal-transcript-scrollbar").is_some());
    assert!(v.debug_bounds("thread-timeline").is_some());

    // Streaming auto-follow must NOT trigger wheel/drag reveal.
    push_msg(
        &w,
        &mut v,
        "m-24",
        MessageRole::Assistant,
        "Streaming line 1\n\nStreaming line 2\n\nStreaming line 3",
    );
    let (m1, o1) = scroll_pos(&w, &v);
    assert!(m1 > m0 && o1 == -m1);
    let (sb_rev_after, tl_rev_after) = w
        .read_with(&v, |ws, _| {
            let tr = &ws.workspace.transcript;
            (tr.scrollbar.is_revealed(), tr.timeline.is_revealed())
        })
        .unwrap();
    assert!(!sb_rev_after && !tl_rev_after, "streaming must not reveal");

    // JumpToMessage via bound callback wrapper jumps to m-0 and disarms pinned.
    let cb = w.update(&mut v, |_, _, cx| bind_transcript_cb(cx)).unwrap();
    v.update(|win, app| {
        cb(TranscriptAction::JumpToMessage("m-0".into()), win, app);
    });
    draw_frame(&mut v);
    let (_, o_jump) = scroll_pos(&w, &v);
    let pinned_after_jump = w
        .read_with(&v, |ws, _| ws.transcript_follow.is_pinned())
        .unwrap();
    assert!(!pinned_after_jump);
    assert!(o_jump > -m1 + px(150.0), "jumped near top: {o_jump:?}");

    // Streaming growth after jump must not yank back to bottom.
    push_msg(
        &w,
        &mut v,
        "m-25",
        MessageRole::Assistant,
        "Extra delta\n\nMore lines\n\nStill streaming",
    );
    let (m2, o2) = scroll_pos(&w, &v);
    assert!(m2 > m1 && o2 == o_jump, "no yank after jump");
    assert!(
        !w.read_with(&v, |ws, _| ws.transcript_follow.is_pinned())
            .unwrap()
    );

    // 900 ms reveal via deterministic GPUI fake clock (zero wall-clock sleeps).
    w.update(&mut v, |ws, _, cx| on_wheel_reveal(ws, cx))
        .unwrap();
    draw_frame(&mut v);
    let revealed = |vc: &VisualTestContext| {
        w.read_with(vc, |ws, _| {
            let tr = &ws.workspace.transcript;
            (tr.scrollbar.is_revealed(), tr.timeline.is_revealed())
        })
        .unwrap()
    };
    assert_eq!(revealed(&v), (true, true));
    v.background_executor
        .advance_clock(Duration::from_millis(500));
    v.run_until_parked();
    assert_eq!(revealed(&v), (true, true), "still visible before 900 ms");
    // Re-trigger extends by another 900 ms.
    w.update(&mut v, |ws, _, cx| on_wheel_reveal(ws, cx))
        .unwrap();
    v.background_executor
        .advance_clock(Duration::from_millis(500));
    v.run_until_parked();
    assert_eq!(revealed(&v), (true, true), "old epoch cancelled");
    v.background_executor
        .advance_clock(Duration::from_millis(450));
    v.run_until_parked();
    assert_eq!(revealed(&v), (false, false), "clears on matching epoch");

    // Session switch and disconnect both reset reveal immediately.
    w.update(&mut v, |ws, _, cx| on_wheel_reveal(ws, cx))
        .unwrap();
    assert_eq!(revealed(&v), (true, true));
    edit(&w, &mut v, |ws| {
        ws.workspace.active_session_id = Some("live-2".into());
    });
    assert_eq!(revealed(&v), (false, false), "session switch resets");

    w.update(&mut v, |ws, _, cx| on_wheel_reveal(ws, cx))
        .unwrap();
    assert_eq!(revealed(&v), (true, true));
    edit(&w, &mut v, |ws| {
        ws.connection_mode = ConnectionMode::Disconnected;
    });
    assert_eq!(revealed(&v), (false, false), "disconnect resets");

    // Reconnect and verify live_bridge `hermes.desktop.hideThreadTimeline` toggle & persistence.
    edit(&w, &mut v, |ws| {
        ws.connection_mode = ConnectionMode::Connected;
    });
    let dir = temp_dir("bridge");
    let path = dir.join(PREFS_FILE_NAME);
    w.update(&mut v, |ws, win, cx| {
        let on = [json!({"values": {"hermes.desktop.hideThreadTimeline": true}})];
        assert!(!ws.apply_guest_ui_preferences_at(&on, win, cx, Some(&path)));
        assert!(ws.workspace.transcript.hide_timeline);
        assert!(ws.workspace.transcript.timeline.hide_timeline());
        // seed: true and bogus values are ignored.
        let seed = [json!({"seed": true, "values": {"hermes.desktop.hideThreadTimeline": false}})];
        assert!(!ws.apply_guest_ui_preferences_at(&seed, win, cx, Some(&path)));
        let bad = [json!({"values": {"hermes.desktop.hideThreadTimeline": "bogus"}})];
        assert!(!ws.apply_guest_ui_preferences_at(&bad, win, cx, Some(&path)));
        assert!(ws.workspace.transcript.hide_timeline);
    })
    .unwrap();
    assert!(load_hide_thread_timeline_from(&path));
    draw_frame(&mut v);
    assert!(v.debug_bounds("thread-timeline").is_none(), "rail hidden");
    assert!(v.debug_bounds("portal-transcript-scrollbar").is_some());

    // `null` resets to default `false` (rail returns).
    w.update(&mut v, |ws, win, cx| {
        let reset = [json!({"values": {"hermes.desktop.hideThreadTimeline": null}})];
        assert!(!ws.apply_guest_ui_preferences_at(&reset, win, cx, Some(&path)));
        assert!(!ws.workspace.transcript.hide_timeline);
        // state_preset updates in memory without persisting to disk.
        ws.options.state_preset = Some("01-empty".into());
        let preset_hide = [json!({"values": {"hermes.desktop.hideThreadTimeline": true}})];
        assert!(!ws.apply_guest_ui_preferences_at(&preset_hide, win, cx, Some(&path)));
        assert!(ws.workspace.transcript.hide_timeline);
        ws.options.state_preset = None;
        ws.workspace.transcript.hide_timeline = false;
        ws.workspace.transcript.timeline.set_hide_timeline(false);
        cx.notify();
    })
    .unwrap();
    assert!(!load_hide_thread_timeline_from(&path));
    draw_frame(&mut v);
    assert!(v.debug_bounds("thread-timeline").is_some(), "rail restored");
    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn shared_message_tops_keeps_assistant_rows_and_clears_on_session_switch(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("live-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    draw_frame(&mut v);
    draw_frame(&mut v);

    w.update(&mut v, |ws, _, cx| {
        let tr = &ws.workspace.transcript;
        assert!(Rc::ptr_eq(message_tops(ws), &tr.message_tops));
        let tops = tr.message_tops.borrow();
        assert!(tops.contains_key("m-0"), "user top missing");
        assert!(tops.contains_key("m-1"), "assistant top wiped");
        assert!(tr.message_tops_scope.borrow().is_some());
        drop(tops);

        on_wheel_reveal(ws, cx);
        ws.workspace.active_session_id = Some("live-2".into());
        sync_for_render(ws, cx);
        let tr = &ws.workspace.transcript;
        assert!(tr.message_tops.borrow().is_empty());
        assert!(tr.message_tops_scope.borrow().is_none());
        assert!(!ws.timeline.reveal.is_revealed());
    })
    .unwrap();

    // Switching to an empty session keeps shared message_tops empty after render.
    edit(&w, &mut v, |ws| {
        ws.workspace.active_session_id = Some("live-3".into());
        ws.workspace.transcript.messages.clear();
    });
    w.read_with(&v, |ws, _| {
        assert!(message_tops(ws).borrow().is_empty());
        assert!(
            ws.workspace
                .transcript
                .message_tops_scope
                .borrow()
                .as_deref()
                .is_none_or(|s| s.ends_with(":live-3"))
        );
    })
    .unwrap();
}

#[gpui::test]
fn enter_submit_preserves_pending_reply_in_fixture_and_queues_on_busy_live(
    cx: &mut TestAppContext,
) {
    install_test_guards();
    let (fw, mut fv) = open_ws(
        long_transcript_workspace("fix-1", 4),
        ConnectionMode::Fixture,
        (1000.0, 600.0),
        cx,
    );
    fw.update(&mut fv, |ws, win, cx| {
        let reply = ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "Fixture quote".into(),
            message_id: Some("m-1".into()),
            row_id: None,
        };
        ws.handle_transcript_action_in(TranscriptAction::ReplyTo(reply), win, cx);
        assert!(ws.workspace.composer.pending_reply.is_some());
        ws.composer_input.update(cx, |input, cx| {
            input.set_text("Fixture enter reply", cx);
            cx.emit(ComposerInputEvent::Submit("Fixture enter reply".into()));
        });
    })
    .unwrap();
    fw.read_with(&fv, |ws, _| {
        assert_eq!(ws.workspace.composer.pending_reply, None);
        let last = ws.workspace.transcript.messages.last().expect("pushed");
        assert_eq!(last.content, "Fixture enter reply");
        assert_eq!(
            last.reply_to.as_ref().map(|r| r.excerpt.as_str()),
            Some("Fixture quote")
        );
    })
    .unwrap();

    // Busy live thread: Enter queues quoted reply instead of being blocked by `!busy` or steering.
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.busy_input_mode = Some(BusyInputMode::Steer);
    client.tabs[0].chat.id = "sess-1".into();
    client.tabs[0].chat.stored = "sess-1".into();
    client.tabs[0].chat.busy = true;
    let a0 = client.tabs[0].chat.push("assistant", "Original".into());
    client.tabs[0].chat.rows[a0].durable_id = Some(420);
    let row_key = client.tabs[0].chat.rows[a0].key;
    cx.update(|cx| cx.set_global(Pcg(client)));

    let lw = cx.add_window(|win, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), win, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let mut lv = VisualTestContext::from_window(lw.into(), cx);
    lw.update(&mut lv, |ws, win, cx| {
        let reply = ReplyTo {
            author: ReplyToAuthor::Assistant,
            excerpt: "Original".into(),
            message_id: Some(format!("row-{row_key}")),
            row_id: None,
        };
        ws.handle_transcript_action_in(TranscriptAction::ReplyTo(reply), win, cx);
        assert!(ws.workspace.composer.busy);
        assert!(ws.workspace.composer.pending_reply.is_some());
        ws.composer_input.update(cx, |input, cx| {
            input.set_text("Busy enter reply", cx);
            cx.emit(ComposerInputEvent::Submit("Busy enter reply".into()));
        });
    })
    .unwrap();
    lw.read_with(&lv, |ws, _| {
        assert_eq!(ws.workspace.composer.pending_reply, None);
        assert!(ws.workspace.composer.text.is_empty());
    })
    .unwrap();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { method, .. } = cmd {
            assert_ne!(method, "session.steer");
            assert_ne!(method, "session.redirect");
            assert_ne!(method, "prompt.steer");
        }
    }
    cx.update(|cx| {
        let q = &cx.global::<Pcg>().0.tabs[0].queue.entries;
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].text, "Busy enter reply");
        assert_eq!(q[0].reply_to.as_ref().and_then(|r| r.row_id), Some(420));
    });
}

#[gpui::test]
fn abandoned_scrollbar_drag_refreshes_and_starts_hide_timer(cx: &mut TestAppContext) {
    install_test_guards();
    let (w, mut v) = open_ws(
        long_transcript_workspace("live-1", 24),
        ConnectionMode::Connected,
        (1200.0, 600.0),
        cx,
    );
    draw_frame(&mut v);
    draw_frame(&mut v);

    let lane = v
        .debug_bounds("portal-transcript-scrollbar")
        .expect("scrollbar lane");
    let (max_y, off_y) = scroll_pos(&w, &v);
    let geom = scrollbar_geometry(
        -f32::from(off_y),
        f32::from(max_y),
        f32::from(lane.size.height),
    )
    .expect("thumb geometry");
    let thumb_pt = point(
        lane.center().x,
        lane.origin.y + px(geom.thumb_y + geom.thumb_h * 0.5),
    );

    v.simulate_mouse_down(thumb_pt, MouseButton::Left, Modifiers::default());
    v.simulate_mouse_move(
        point(thumb_pt.x, thumb_pt.y - px(16.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    draw_frame(&mut v);
    assert!(v.update(|_, app| app.has_active_drag()));
    w.read_with(&v, |ws, _| {
        assert!(ws.workspace.transcript.scrollbar.is_dragging());
        assert!(ws.timeline.reveal.is_revealed());
    })
    .unwrap();

    // Drop the active drag without mouse-up; prepaint's deferred refresh must start the fade timer
    // without requiring an extra manual draw.
    v.update(|win, app| assert!(app.stop_active_drag(win)));
    w.read_with(&v, |ws, _| {
        assert!(!ws.workspace.transcript.scrollbar.is_dragging());
        assert!(ws.workspace.transcript.scrollbar.is_revealed());
    })
    .unwrap();
    v.background_executor
        .advance_clock(Duration::from_millis(500));
    v.run_until_parked();
    w.read_with(&v, |ws, _| {
        assert!(ws.workspace.transcript.scrollbar.is_revealed());
    })
    .unwrap();
    v.background_executor
        .advance_clock(SCROLL_REVEAL_DURATION - Duration::from_millis(450));
    v.run_until_parked();
    w.read_with(&v, |ws, _| {
        let tr = &ws.workspace.transcript;
        assert!(!tr.scrollbar.is_revealed());
        assert!(!tr.timeline.is_revealed());
    })
    .unwrap();
}
