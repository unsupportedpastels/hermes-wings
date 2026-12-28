use std::time::Duration;

use gpui::{
    ClipboardItem, EntityInputHandler, Focusable, Keystroke, Modifiers, MouseButton,
    TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use serde_json::{Value, json};
use wings_protocol::api::Event;
use wings_protocol::core::chat::Chat;
use wings_protocol::core::status_stack::BackgroundState;
use wings_ui::scale::design;
use wings_ui::work;

use super::*;
use crate::workspace::WingsWorkspace as Ws;

fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

fn open_sized(
    cx: &mut TestAppContext,
    w_px: f32,
    h_px: f32,
) -> (WindowHandle<Ws>, VisualTestContext) {
    let win = cx.open_window(size(px(w_px), px(h_px)), |w, cx| {
        let mut ws = Ws::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    draw(&mut vcx);
    (win, vcx)
}

fn reply_ok(cx: &mut VisualTestContext, id: u64, val: Value) {
    cx.update(|_, app| {
        app.global_mut::<Pcg>().0.event(Event::Result {
            id,
            result: Ok(val),
        });
    });
}

fn send_event(cx: &mut VisualTestContext, kind: &str, sid: &str, payload: Value) {
    cx.update(|_, app| {
        app.global_mut::<Pcg>().0.event(Event::Notification {
            method: "event".into(),
            params: json!({
                "type": kind,
                "profile": "default",
                "session_id": sid,
                "payload": payload,
            }),
        });
    });
}

fn sync_and_draw(win: WindowHandle<Ws>, vcx: &mut VisualTestContext) {
    win.update(vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    draw(vcx);
}

#[gpui::test]
fn live_stop_from_row_click_waits_for_kill_receipt_and_collapses_on_empty(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_sized(cx, 1100.0, 680.0);
    sync_and_draw(win, &mut vcx);
    let id1 = drain_process_lists(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        id1,
        json!({"processes": [{"session_id": "p1", "command": "sleep 999", "status": "running"}]}),
    );
    sync_and_draw(win, &mut vcx);

    // Click section header to expand the background row.
    let hdr = vcx
        .debug_bounds("status-section-trigger")
        .expect("collapsed background header")
        .center();
    vcx.simulate_click(hdr, Modifiers::none());
    draw(&mut vcx);
    assert!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.status_stack_expanded)
            .unwrap()
    );
    let _ = drain_rpcs(&mut rx);

    assert!(
        !win.read_with(&vcx, |ws, _| ws.browser_pane.tools.covers_browser())
            .unwrap()
    );
    // Click Stop (x) on the running row: must not open the terminal panel.
    let stop_pt = vcx
        .debug_bounds("status-bg-stop")
        .expect("stop button")
        .center();
    vcx.simulate_mouse_down(stop_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(stop_pt, MouseButton::Left, Modifiers::none());
    draw(&mut vcx);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.browser_pane.tools.covers_browser())
            .unwrap(),
        "clicking Stop must not also open the right-panel terminal"
    );
    let kills: Vec<_> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "process.kill")
        .collect();
    assert_eq!(kills.len(), 1);
    assert_eq!(kills[0].2["process_id"], "p1");
    assert_eq!(kills[0].2["session_id"], "rt-1");

    // Row stays visible while process.kill is still in flight.
    assert!(vcx.debug_bounds("status-bg-stop").is_some());

    // A non-gone error keeps the row so the user can retry.
    reply_ok(
        &mut vcx,
        kills[0].0,
        json!({"status": "error", "error": "permission denied"}),
    );
    sync_and_draw(win, &mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.background_task_count)
            .unwrap(),
        1
    );
    assert!(vcx.debug_bounds("status-bg-stop").is_some());
    let _ = drain_rpcs(&mut rx);

    // Retry Stop and succeed -> row drops, tray disappears, expanded resets to false.
    let stop_pt = vcx.debug_bounds("status-bg-stop").unwrap().center();
    vcx.simulate_mouse_down(stop_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(stop_pt, MouseButton::Left, Modifiers::none());
    draw(&mut vcx);
    let kill2 = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "process.kill")
        .expect("second process.kill")
        .0;
    reply_ok(&mut vcx, kill2, json!({"status": "ok"}));
    sync_and_draw(win, &mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        assert_eq!(ws.workspace.composer.background_task_count, 0);
        assert!(!ws.workspace.composer.show_status_grip);
        assert!(!ws.workspace.composer.status_stack_expanded);
    })
    .unwrap();
    assert!(vcx.debug_bounds("composer-status-stack").is_none());

    // A stale/in-flight process.list still listing p1 must not resurrect it;
    // a brand new p2 later starts collapsed (matching Desktop's unmounted StatusSection).
    if let Some((pl_id, _)) = drain_process_lists(&mut rx).pop() {
        reply_ok(
            &mut vcx,
            pl_id,
            json!({"processes": [
                {"session_id": "p1", "command": "sleep 999", "status": "exited", "exit_code": 143},
                {"session_id": "p2", "command": "new job", "status": "running"}
            ]}),
        );
        sync_and_draw(win, &mut vcx);
        win.update(&mut vcx, |ws, _, _| {
            assert_eq!(ws.workspace.composer.background_task_count, 1);
            assert!(!ws.workspace.composer.status_stack_expanded);
        })
        .unwrap();
        assert!(vcx.debug_bounds("status-bg-stop").is_none());
    }
}

#[gpui::test]
fn live_two_tasks_one_ends_and_self_exit_linger_and_simple_grip(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_sized(cx, 1100.0, 680.0);
    sync_and_draw(win, &mut vcx);
    let id1 = drain_process_lists(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        id1,
        json!({"processes": [
            {"session_id": "p1", "command": "job one", "status": "running"},
            {"session_id": "p2", "command": "job two", "status": "running"}
        ]}),
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.status_stack_expanded = true;
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    draw(&mut vcx);
    let _ = drain_rpcs(&mut rx);

    // Gateway announces process completion via `status.update` (kind: "process").
    send_event(
        &mut vcx,
        "status.update",
        "rt-1",
        json!({"kind": "process"}),
    );
    sync_and_draw(win, &mut vcx);
    let id2 = drain_process_lists(&mut rx)[0].0;
    // p1 finishes with exit 0; p2 keeps running. Order must stay [p1, p2].
    reply_ok(
        &mut vcx,
        id2,
        json!({"processes": [
            {"session_id": "p2", "command": "job two", "status": "running"},
            {"session_id": "p1", "command": "job one", "status": "exited", "exit_code": 0}
        ]}),
    );
    sync_and_draw(win, &mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        let rows = &ws.workspace.composer.status_stack.background;
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].id.as_str(), rows[0].state),
            ("p1", BackgroundState::Done)
        );
        assert_eq!(
            (rows[1].id.as_str(), rows[1].state),
            ("p2", BackgroundState::Running)
        );
        assert_eq!(ws.workspace.composer.background_task_count, 1);
    })
    .unwrap();
    assert!(vcx.debug_bounds("status-bg-dismiss").is_some());
    assert!(vcx.debug_bounds("status-bg-stop").is_some());

    // After 4s, p1 auto-dismisses; p2 stays running and section stays expanded.
    vcx.executor().advance_clock(Duration::from_secs(4));
    draw(&mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        assert!(
            ws.workspace
                .composer
                .status_stack
                .dismissed_background
                .contains("p1")
        );
        assert_eq!(ws.workspace.composer.background_task_count, 1);
        assert!(ws.workspace.composer.status_stack_expanded);
    })
    .unwrap();

    // 5s poll is still armed because p2 is still running.
    let now = vcx.executor().now() + Duration::from_secs(2);
    win.update(&mut vcx, |ws, _, cx| tick_at(ws, true, now, cx))
        .unwrap();
    let id3 = drain_process_lists(&mut rx)[0].0;
    // p2 fails silently (exit_code: 2).
    reply_ok(
        &mut vcx,
        id3,
        json!({"processes": [
            {"session_id": "p2", "command": "job two", "status": "exited", "exit_code": 2}
        ]}),
    );
    sync_and_draw(win, &mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        let p2 = ws
            .workspace
            .composer
            .status_stack
            .background
            .iter()
            .find(|p| p.id == "p2")
            .unwrap();
        assert_eq!(p2.state, BackgroundState::Failed);
        assert_eq!(p2.exit_code, Some(2));
        assert!(ws.workspace.composer.show_status_grip);
    })
    .unwrap();

    // In Simple mode, a finished task alone must NOT show an empty grip pill.
    win.update(&mut vcx, |ws, w, cx| {
        ws.workspace.composer.status_ui.simple = true;
        ws.sync_from_client(w, cx);
        assert!(!ws.workspace.composer.show_status_grip);
        ws.workspace.composer.status_ui.simple = false;
        ws.sync_from_client(w, cx);
        assert!(ws.workspace.composer.show_status_grip);
    })
    .unwrap();

    // Still present at +5s (failure lingers 12s), gone at +12s.
    vcx.executor().advance_clock(Duration::from_secs(5));
    draw(&mut vcx);
    assert!(
        !win.read_with(&vcx, |ws, _| {
            ws.workspace
                .composer
                .status_stack
                .dismissed_background
                .contains("p2")
        })
        .unwrap()
    );
    vcx.executor().advance_clock(Duration::from_secs(8));
    draw(&mut vcx);
    win.update(&mut vcx, |ws, _, _| {
        assert!(
            ws.workspace
                .composer
                .status_stack
                .dismissed_background
                .contains("p2")
        );
        assert!(!ws.workspace.composer.show_status_grip);
        assert!(!ws.workspace.composer.status_stack_expanded);
    })
    .unwrap();
}

#[gpui::test]
fn live_output_and_tray_changes_keep_composer_and_scrolled_up_position(cx: &mut TestAppContext) {
    install_test_guards();
    let (mut client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    // Populate a long transcript so the viewport scrolls substantially.
    let msgs: Vec<Value> = (0..40)
        .map(|i| {
            json!({
                "role": if i % 2 == 0 { "user" } else { "assistant" },
                "text": format!("line {i} — padding text for transcript height"),
                "row_id": i + 1
            })
        })
        .collect();
    client.tabs[0].chat = Chat::snapshot(
        &json!({"session_id": "rt-1", "stored_session_id": "s-1", "messages": msgs}),
    );
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_sized(cx, 1000.0, 520.0);
    sync_and_draw(win, &mut vcx);
    let id1 = drain_process_lists(&mut rx)[0].0;
    reply_ok(&mut vcx, id1, json!({"processes": []}));
    sync_and_draw(win, &mut vcx);
    let _ = drain_rpcs(&mut rx);

    let composer_bottom = |vcx: &mut VisualTestContext| {
        let b = vcx
            .debug_bounds("composer-rich-input")
            .expect("composer input");
        design(b.origin.y + b.size.height)
    };
    let scroll_y = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| design(ws.transcript_scroll.offset().y))
            .unwrap()
    };
    let max_y = |vcx: &VisualTestContext| {
        win.read_with(vcx, |ws, _| design(ws.transcript_scroll.max_offset().y))
            .unwrap()
    };
    assert!(max_y(&vcx) > 300.0, "transcript must overflow viewport");
    let base_bottom = composer_bottom(&mut vcx);

    // 1. Scroll up manually and verify position holds across appear / expand / grow / output / hide.
    win.update(&mut vcx, |ws, w, cx| {
        ws.transcript_scroll.set_offset(point(px(0.0), px(-180.0)));
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    draw(&mut vcx);
    let held_y = scroll_y(&vcx);
    assert!(held_y < -100.0);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.transcript_follow.is_pinned())
            .unwrap()
    );

    let mut clock = vcx.executor().now();
    let mut apply_list =
        |vcx: &mut VisualTestContext, rx: &mut UnboundedReceiver<Command>, procs: Value| {
            clock += Duration::from_secs(6);
            win.update(vcx, |ws, _, cx| on_focus_at(ws, true, clock, cx))
                .unwrap();
            let pid = drain_process_lists(rx)[0].0;
            reply_ok(vcx, pid, json!({"processes": procs}));
            sync_and_draw(win, vcx);
        };

    // Appear (collapsed, 1 task)
    apply_list(
        &mut vcx,
        &mut rx,
        json!([{"session_id": "p1", "command": "watch", "status": "running", "output_tail": "a"}]),
    );
    assert!((composer_bottom(&mut vcx) - base_bottom).abs() <= 1.0);
    assert!((scroll_y(&vcx) - held_y).abs() <= 1.0);

    // Expand (1 row)
    win.update(&mut vcx, |ws, _, cx| {
        ws.workspace.composer.status_stack_expanded = true;
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);
    assert!((composer_bottom(&mut vcx) - base_bottom).abs() <= 1.0);
    assert!((scroll_y(&vcx) - held_y).abs() <= 1.0);
    let tray_h_1 = design(
        vcx.debug_bounds("composer-status-stack")
            .unwrap()
            .size
            .height,
    );

    // Grow to 2 rows
    apply_list(
        &mut vcx,
        &mut rx,
        json!([
            {"session_id": "p1", "command": "watch", "status": "running", "output_tail": "a"},
            {"session_id": "p2", "command": "build", "status": "running", "output_tail": "b"}
        ]),
    );
    let tray_h_2 = design(
        vcx.debug_bounds("composer-status-stack")
            .unwrap()
            .size
            .height,
    );
    assert!(tray_h_2 > tray_h_1 + 10.0);
    assert!((composer_bottom(&mut vcx) - base_bottom).abs() <= 1.0);
    assert!((scroll_y(&vcx) - held_y).abs() <= 1.0);

    // Output updates (both agent.terminal.output for listed p1 and output_tail in process.list)
    let ptr_before = win
        .read_with(&vcx, |ws, _| {
            ws.workspace.composer.status_stack.background.as_ptr()
        })
        .unwrap();
    let builds_before = work::so_far().chat_builds;
    send_event(
        &mut vcx,
        "agent.terminal.output",
        "rt-1",
        json!({"process_id": "p1", "chunk": "line 1\nline 2\n"}),
    );
    win.update(&mut vcx, |ws, w, cx| ws.sync_from_client(w, cx))
        .unwrap();
    vcx.run_until_parked();
    assert!(
        drain_process_lists(&mut rx).is_empty(),
        "listed process output must not re-fetch process.list"
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.composer.status_stack.background.as_ptr()
        })
        .unwrap(),
        ptr_before
    );
    assert_eq!(work::so_far().chat_builds - builds_before, 0);

    // output_tail-only change in process.list keeps Vec identity, tray height, composer, and scroll.
    apply_list(
        &mut vcx,
        &mut rx,
        json!([
            {"session_id": "p1", "command": "watch", "status": "running", "output_tail": "a\nline 3\n"},
            {"session_id": "p2", "command": "build", "status": "running", "output_tail": "b\nline 4\n"}
        ]),
    );
    assert_eq!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.composer.status_stack.background.as_ptr()
        })
        .unwrap(),
        ptr_before
    );
    assert_eq!(
        design(
            vcx.debug_bounds("composer-status-stack")
                .unwrap()
                .size
                .height
        ),
        tray_h_2
    );
    assert!((scroll_y(&vcx) - held_y).abs() <= 1.0);
    assert!((composer_bottom(&mut vcx) - base_bottom).abs() <= 1.0);
    assert!(
        !win.read_with(&vcx, |ws, _| ws.transcript_follow.is_pinned())
            .unwrap()
    );

    // Shrink back to 0 (tasks gone)
    apply_list(&mut vcx, &mut rx, json!([]));
    assert!(vcx.debug_bounds("composer-status-stack").is_none());
    assert!((composer_bottom(&mut vcx) - base_bottom).abs() <= 1.0);
    assert!((scroll_y(&vcx) - held_y).abs() <= 1.0);

    // 2. Pin to bottom and confirm appearing/expanding tray keeps the latest message visible.
    win.update(&mut vcx, |ws, w, cx| {
        ws.transcript_scroll.scroll_to_bottom();
        let my = design(ws.transcript_scroll.max_offset().y);
        ws.transcript_follow.pin_to_bottom(-my, my);
        ws.sync_from_client(w, cx);
    })
    .unwrap();
    draw(&mut vcx);
    apply_list(
        &mut vcx,
        &mut rx,
        json!([{"session_id": "p3", "command": "tail", "status": "running"}]),
    );
    win.update(&mut vcx, |ws, _, _| {
        assert!(ws.transcript_follow.is_pinned());
        let my = design(ws.transcript_scroll.max_offset().y);
        let oy = design(ws.transcript_scroll.offset().y);
        assert!((oy + my).abs() <= 2.0, "oy={oy} my={my}");
    })
    .unwrap();
}

#[gpui::test]
fn live_subagent_started_background_task_triggers_sync(cx: &mut TestAppContext) {
    install_test_guards();
    let (client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_sized(cx, 1000.0, 600.0);
    sync_and_draw(win, &mut vcx);
    let id1 = drain_process_lists(&mut rx)[0].0;
    reply_ok(&mut vcx, id1, json!({"processes": []}));
    sync_and_draw(win, &mut vcx);
    let _ = drain_rpcs(&mut rx);

    // Non-terminal subagent.complete must NOT trigger process.list.
    send_event(
        &mut vcx,
        "subagent.complete",
        "rt-1",
        json!({"id": "sa-1", "status": "running"}),
    );
    sync_and_draw(win, &mut vcx);
    assert!(drain_process_lists(&mut rx).is_empty());

    // Terminal subagent.complete triggers process.list (handoff).
    send_event(
        &mut vcx,
        "subagent.complete",
        "rt-1",
        json!({"id": "sa-1", "status": "completed"}),
    );
    sync_and_draw(win, &mut vcx);
    let id2 = drain_process_lists(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        id2,
        json!({"processes": [{"session_id": "p-child", "command": "child job", "status": "running"}]}),
    );
    sync_and_draw(win, &mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.background_task_count)
            .unwrap(),
        1
    );

    // Deferred tool_call wrapping delegate_task triggers process.list.
    send_event(
        &mut vcx,
        "tool.complete",
        "rt-1",
        json!({"tool_id": "tc-1", "name": "tool_call", "args": {"calls": [{"name": "delegate_task"}]}}),
    );
    sync_and_draw(win, &mut vcx);
    let id3 = drain_process_lists(&mut rx)[0].0;

    // While id3 is still in flight, an unlisted agent.terminal.output marks dirty again;
    // once id3 settles without p-sub2, id4 fires immediately.
    send_event(
        &mut vcx,
        "agent.terminal.output",
        "rt-1",
        json!({"process_id": "p-sub2", "chunk": "booting\n"}),
    );
    send_event(
        &mut vcx,
        "agent.terminal.output",
        "rt-1",
        json!({"process_id": "p-sub2", "chunk": "still booting\n"}),
    );
    sync_and_draw(win, &mut vcx);
    assert!(drain_process_lists(&mut rx).is_empty());
    reply_ok(
        &mut vcx,
        id3,
        json!({"processes": [{"session_id": "p-child", "command": "child job", "status": "running"}]}),
    );
    sync_and_draw(win, &mut vcx);
    let id4 = drain_process_lists(&mut rx)[0].0;
    reply_ok(
        &mut vcx,
        id4,
        json!({"processes": [
            {"session_id": "p-child", "command": "child job", "status": "running"},
            {"session_id": "p-sub2", "command": "sub worker", "status": "running"}
        ]}),
    );
    sync_and_draw(win, &mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| ws.workspace.composer.background_task_count)
            .unwrap(),
        2
    );
}

#[gpui::test]
fn live_workspace_steer_input_editing_clipboard_ime_and_submit(cx: &mut TestAppContext) {
    install_test_guards();
    let (mut client, mut rx, _) = setup_client(&[("s-1", "rt-1")]);
    client.tabs[0].chat = Chat::snapshot(&json!({
        "session_id": "rt-1",
        "stored_session_id": "s-1",
        "messages": [{"role": "assistant", "text": "transcript line", "row_id": 1}]
    }));
    cx.update(|app| {
        register_globals(app, RuntimeOptions::default(), None);
        app.set_global(Pcg(client));
    });
    let (win, mut vcx) = open_sized(cx, 1000.0, 680.0);
    sync_and_draw(win, &mut vcx);
    let _ = drain_rpcs(&mut rx);

    // Seed a running subagent and select it in the expanded section.
    send_event(
        &mut vcx,
        "subagent.start",
        "rt-1",
        json!({"id": "sa-1", "goal": "investigate", "status": "running"}),
    );
    win.update(&mut vcx, |ws, w, cx| {
        ws.sync_from_client(w, cx);
        ws.workspace.composer.subagents.expanded = true;
        ws.workspace.composer.subagents.selected_id = Some("sa-1".into());
        cx.notify();
    })
    .unwrap();
    draw(&mut vcx);

    let steer = win
        .read_with(&vcx, |ws, _| {
            ws.trigger_bounds
                .steer_input()
                .expect("steer input created in workspace")
        })
        .unwrap();
    win.update(&mut vcx, |_, w, cx| w.focus(&steer.focus_handle(cx), cx))
        .unwrap();
    vcx.run_until_parked();

    let send_k = |vcx: &mut VisualTestContext, k: &str, m: Modifiers| {
        vcx.dispatch_keystroke(
            win.into(),
            Keystroke {
                modifiers: m,
                key: k.into(),
                key_char: None,
            },
        );
        draw(vcx);
    };

    vcx.simulate_input("focus tests");
    draw(&mut vcx);
    assert_eq!(
        win.read_with(&vcx, |ws, _| {
            ws.workspace.composer.subagents.drafts.get("sa-1").cloned()
        })
        .unwrap()
        .as_deref(),
        Some("focus tests")
    );

    // Cmd/Ctrl+A selects steer input text and must NOT select the transcript.
    let cmd = Modifiers::command();
    send_k(&mut vcx, "a", cmd);
    assert!(
        !win.read_with(&vcx, |ws, _| ws
            .workspace
            .transcript
            .selection
            .has_selection())
            .unwrap()
    );
    vcx.write_to_clipboard(ClipboardItem::new_string("old".into()));
    send_k(&mut vcx, "c", cmd);
    assert_eq!(
        vcx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("focus tests")
    );

    // Move to end, then IME composition + Escape unmarks without blurring, then Enter submits.
    send_k(&mut vcx, "right", cmd);
    win.update(&mut vcx, |_, w, cx| {
        steer.update(cx, |inp, cx| {
            inp.replace_and_mark_text_in_range(None, "!", None, w, cx);
        });
    })
    .unwrap();
    draw(&mut vcx);
    send_k(&mut vcx, "escape", Modifiers::none());
    assert!(vcx.update(|w, cx| steer.focus_handle(cx).is_focused(w)));
    assert_eq!(
        vcx.read(|cx| steer.read(cx).text().to_owned()),
        "focus tests!"
    );

    // Plain Escape when not composing blurs without issuing session.interrupt.
    let _ = drain_rpcs(&mut rx);
    send_k(&mut vcx, "escape", Modifiers::none());
    assert!(vcx.update(|w, cx| !steer.focus_handle(cx).is_focused(w)));
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .all(|(_, m, _)| m != "session.interrupt")
    );

    // Re-focus and press Enter -> submits subagent.steer with the drafted text.
    win.update(&mut vcx, |_, w, cx| w.focus(&steer.focus_handle(cx), cx))
        .unwrap();
    vcx.run_until_parked();
    send_k(&mut vcx, "enter", Modifiers::none());
    let steers: Vec<_> = drain_rpcs(&mut rx)
        .into_iter()
        .filter(|(_, m, _)| m == "subagent.steer")
        .collect();
    assert_eq!(steers.len(), 1);
    assert_eq!(
        steers[0].2["message"]
            .as_str()
            .or(steers[0].2["text"].as_str())
            .or(steers[0].2["instruction"].as_str()),
        Some("focus tests!")
    );
}
