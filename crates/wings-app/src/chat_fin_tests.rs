//! Integration checks for split-pane notices, focus, and lifecycle.
use super::*;
use crate::notif_items::MEET_HERMES_ID;
use crate::workspace::workspace_scroll::timeline_glue::{self, navigation as rail};
use gpui::{Modifiers, MouseButton};
use std::time::{Duration, Instant};
use wings_shell::model::{ToastItem, ToastTone};
use wings_transcript::approval_state::ApprovalMenu;

fn toast_ids(rig: &Rig, cx: &TestAppContext) -> Vec<String> {
    rig.main
        .read_with(cx, |ws, _| {
            ws.shell.toasts.iter().map(|t| t.id.clone()).collect()
        })
        .unwrap()
}

fn view_of(cx: &TestAppContext, name: &str) -> u64 {
    cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.chat.stored == name)
            .unwrap()
            .view_id
    })
}

fn draw_frame(v: &mut VisualTestContext) {
    v.update(|w, app| {
        w.refresh();
        w.draw(app).clear(app);
    });
    v.run_until_parked();
}

fn click_close_group(v: &mut VisualTestContext) {
    let p = v
        .debug_bounds("close-chat-group")
        .expect("close-chat-group")
        .center();
    v.simulate_mouse_move(p, None, Modifiers::none());
    v.simulate_mouse_down(p, MouseButton::Left, Modifiers::none());
    v.simulate_mouse_up(p, MouseButton::Left, Modifiers::none());
    v.run_until_parked();
}

#[gpui::test]
fn split_jump_notice_clears_per_pane_and_on_close(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-jump", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let (va, vb) = (view_of(cx, "a"), view_of(cx, "b"));
    let (ja, jb) = (format!("timeline-jump-{va}"), format!("timeline-jump-{vb}"));
    rig.main
        .update(cx, |ws, _, _| {
            ws.shell.push_toast(ToastItem::new(
                "keep-me",
                "Other warning",
                ToastTone::Warning,
            ));
        })
        .unwrap();
    let (a, b) = (pane(&rig, "a", cx), pane(&rig, "b", cx));
    a.update(cx, |ws, cx| rail::wanted::gone(ws, cx));
    b.update(cx, |ws, cx| rail::wanted::gone(ws, cx));
    cx.run_until_parked();
    assert_eq!(
        toast_ids(&rig, cx),
        vec!["keep-me".into(), ja.clone(), jb.clone()]
    );

    // A new jump click in pane a clears only pane a's notice.
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    v.update(|w, cx| {
        let msg = a.read(cx).workspace.transcript.messages[0].id.clone();
        let dispatch = a.update(cx, |_, cx| timeline_glue::bind_transcript_cb(cx));
        dispatch(TranscriptAction::JumpToMessage(msg), w, cx);
    });
    v.run_until_parked();
    assert_eq!(toast_ids(&rig, cx), vec!["keep-me".into(), jb.clone()]);

    // A same-chat reconnect keeps pane b's notice.
    lose_and_redial(&rig, cx);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    assert_eq!(toast_ids(&rig, cx), vec!["keep-me".into(), jb.clone()]);

    // Repeated fixed-id approval failure in pane b deduplicates instead of stacking.
    let b = pane(&rig, "b", cx);
    for _ in 0..2 {
        b.update(cx, |ws, cx| {
            ws.shell.dismiss_toast("approval-send-failed");
            ws.shell.push_toast(ToastItem::new(
                "approval-send-failed",
                "Approval failed",
                ToastTone::Warning,
            ));
            cx.notify();
        });
        cx.run_until_parked();
    }
    let af = format!("approval-send-failed-{vb}");
    assert_eq!(
        toast_ids(&rig, cx)
            .iter()
            .filter(|id| id.as_str() == af)
            .count(),
        1,
        "toasts={:?}",
        toast_ids(&rig, cx)
    );

    // Clearing then immediately posting a fresh jump notice keeps the new one.
    let a = pane(&rig, "a", cx);
    a.update(cx, |ws, cx| {
        rail::wanted::gone(ws, cx);
        rail::wanted::clear_notice(ws, cx);
        rail::wanted::gone(ws, cx);
    });
    cx.run_until_parked();
    assert!(toast_ids(&rig, cx).contains(&ja));
    a.update(cx, |ws, cx| {
        ws.workspace.active_session_id = Some("other".into());
        cx.notify();
    });
    draw_frame(&mut v);
    assert_eq!(
        (
            a.read_with(&v, |ws, _| ws.timeline.has_notice()),
            toast_ids(&rig, cx).contains(&ja),
        ),
        (false, false),
        "sync_notice clears changed chat"
    );
    assert!(toast_ids(&rig, cx).contains(&jb));

    // Closing pane b dismisses its jump notice while leaving keep-me intact.
    click_close_group(&mut v);
    assert!(
        !toast_ids(&rig, cx).contains(&jb),
        "close dismisses pane b notice"
    );
    assert!(toast_ids(&rig, cx).contains(&"keep-me".to_owned()));
}

#[gpui::test]
fn split_jump_notice_clears_on_connection_generation_bump(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-jump-gen", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let va = view_of(cx, "a");
    let ja = format!("timeline-jump-{va}");
    pane(&rig, "a", cx).update(cx, |ws, cx| rail::wanted::gone(ws, cx));
    cx.run_until_parked();
    assert!(toast_ids(&rig, cx).contains(&ja));
    rig.main
        .update(cx, |ws, _, _| {
            crate::live_project::live_project_glue::bump_connection_generation(ws);
        })
        .unwrap();
    assert!(!toast_ids(&rig, cx).contains(&ja));
}

#[gpui::test]
fn closing_waiting_pane_to_flat_pauses_its_opening_chat(cx: &mut TestAppContext) {
    let mut window = saved(&["b", "a"], 1, &[]);
    window.tabs[0].agent = "ops".into();
    let mut rig = launch(
        cx,
        "fin-wait-close",
        vec![divided(window, Edge::Right)],
        true,
    );
    sync(cx, rig.main);
    let mut held = Vec::new();
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            held.push((id, params["session_id"].as_str().unwrap_or("").to_owned()));
        }
    }
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let chat = pane(&rig, "a", &v);
    v.update(|w, cx| w.focus(&chat.read(cx).composer_input.focus_handle(cx), cx));
    v.simulate_input("words for a");
    v.simulate_keystrokes("enter");
    v.run_until_parked();
    // Moving to ops while default pane a stays visible does not park a.
    act(&mut v, rig.main, Act::SelectTab("b".into()));
    sync(&mut v, rig.main);
    let is_parked = |cx: &TestAppContext| {
        cx.read_global::<Pcg, _>(|g, _| {
            g.0.tabs
                .iter()
                .find(|t| t.chat.stored == "a")
                .unwrap()
                .queue
                .parked
        })
    };
    assert!(!is_parked(cx));
    // Closing the right pane (a) collapses to flat with b (ops) in front; a must pause.
    click_close_group(&mut v);
    assert!(
        rig.main
            .read_with(cx, |ws, _| ws.live.splits.is_none())
            .unwrap()
    );
    assert!(
        is_parked(cx),
        "closing waiting pane to flat must park its opening chat"
    );
    // Answering a's resume must not send while a is hidden behind ops.
    while let Ok(cmd) = rig.wire.try_recv() {
        if let Command::Rpc {
            id, method, params, ..
        } = cmd
            && method == "session.resume"
        {
            held.push((id, params["session_id"].as_str().unwrap_or("").to_owned()));
        }
    }
    let replies: Vec<_> = held
        .into_iter()
        .filter(|(_, s)| s == "a")
        .map(|(id, _)| Event::Result {
            id,
            result: Ok(json!({"session_id": "rt:a", "stored_session_id": "a", "messages": []})),
        })
        .collect();
    assert!(!replies.is_empty());
    events(&rig, cx, replies);
    sync(cx, rig.main);
    let sent = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .filter(|c| matches!(c, Command::Rpc { method, .. } if method == "prompt.submit"))
        .count();
    assert_eq!(sent, 0, "parked chat must not submit");
}

#[gpui::test]
fn closing_a_pane_keeps_focus_and_typing_in_remaining_chat(cx: &mut TestAppContext) {
    // 1. 2-pane split -> close right pane -> flat composer focused and accepts input.
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-close-focus-1", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    click_close_group(&mut v);
    assert!(
        rig.main
            .read_with(&v, |ws, _| ws.live.splits.is_none())
            .unwrap()
    );
    let focused = rig
        .main
        .update(&mut v, |ws, w, cx| {
            ws.composer_input.focus_handle(cx).is_focused(w)
        })
        .unwrap();
    assert!(
        focused,
        "flat composer must be focused after closing right pane"
    );
    v.simulate_input("after close");
    v.run_until_parked();
    let text = rig
        .main
        .read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned())
        .unwrap();
    assert_eq!(text, "after close");
}

#[gpui::test]
fn closing_last_tab_of_pane_keeps_focus_in_remaining_chat(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-close-focus-2", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    let b_chat = pane(&rig, "b", &v);
    v.update(|w, cx| w.focus(&b_chat.read(cx).composer_input.focus_handle(cx), cx));
    act(&mut v, rig.main, Act::CloseTab("b".into()));
    v.run_until_parked();
    assert!(
        rig.main
            .read_with(&v, |ws, _| ws.live.splits.is_none())
            .unwrap()
    );
    let focused = rig
        .main
        .update(&mut v, |ws, w, cx| {
            ws.composer_input.focus_handle(cx).is_focused(w)
        })
        .unwrap();
    assert!(
        focused,
        "flat composer must be focused after CloseTab collapses split"
    );
}

#[gpui::test]
fn window_blocking_modal_stops_typing_into_front_split_pane(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-modal-key", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    rig.main
        .update(&mut v, |ws, w, cx| {
            assert!(ws.open_guidance(MEET_HERMES_ID, w, cx));
            w.focus(&ws.focus, cx);
            cx.notify();
        })
        .unwrap();
    v.run_until_parked();
    v.simulate_keystrokes("x");
    v.run_until_parked();
    let b = pane(&rig, "b", &v);
    let text = b.read_with(&v, |ws, cx| ws.composer_input.read(cx).text().to_owned());
    assert_eq!(text, "", "typing leaked behind window guidance modal");
}

#[gpui::test]
fn front_pane_approval_menu_blocks_queue_walk(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-appr-walk", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    cx.update_global::<Pcg, _>(|g, _| {
        let t = g.0.tabs.iter_mut().find(|t| t.chat.stored == "b").unwrap();
        t.queue
            .entries
            .push(wings_protocol::core::queue::QueuedPrompt {
                id: "q1".into(),
                text: "queued item".into(),
                ..Default::default()
            });
        t.invalidate_pane();
    });
    let generation = cx.read_global::<Pcg, _>(|g, _| {
        g.0.tabs
            .iter()
            .find(|t| t.chat.stored == "b")
            .unwrap()
            .chat
            .generation
    });
    events(
        &rig,
        cx,
        vec![Event::Notification {
            method: "event".into(),
            params: json!({
                "type": "approval.request",
                "session_id": "rt:b",
                "payload": {
                    "prompt_id": "ask-1",
                    "kind": "approval",
                    "command": "check",
                    "choices": ["once", "deny"],
                    "execution_generation": generation
                }
            }),
        }],
    );
    sync(cx, rig.main);
    let b = pane(&rig, "b", cx);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    draw_frame(&mut v);
    let cid = b
        .read_with(&v, |ws, _| {
            ws.workspace
                .transcript
                .messages
                .iter()
                .find_map(|m| m.approval.as_ref().map(|a| a.id.clone()))
        })
        .expect("approval card rendered on pane b");
    v.update(|w, cx| {
        b.update(cx, |ws, cx| {
            ws.workspace.transcript.approval_ui.menu = Some(ApprovalMenu {
                card: cid,
                selected: Some(0),
            });
            w.focus(&ws.composer_input.focus_handle(cx), cx);
            cx.notify();
        });
    });
    draw_frame(&mut v);
    assert!(
        b.read_with(&v, |ws, _| ws
            .workspace
            .transcript
            .approval_ui
            .menu
            .is_some()),
        "approval menu must remain open on front pane before pressing Up"
    );
    v.simulate_keystrokes("up");
    v.run_until_parked();
    let editing = b.read_with(&v, |ws, _| {
        ws.workspace.composer.queue_ui.editing_id.clone()
    });
    assert_eq!(
        editing, None,
        "queue walk stole Up while front pane approval menu was open"
    );
}

#[gpui::test]
fn split_subagent_seed_follows_newer_source_per_pane(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-subagents", vec![window], true);
    resume(&mut rig, cx);
    sync(cx, rig.main);
    let before = Instant::now() - Duration::from_secs(120);
    while rig.wire.try_recv().is_ok() {}
    cx.update_global::<Pcg, _>(|g, _| {
        g.0.mail.pushes = true;
        g.0.profile_rosters.clear();
        g.0.refresh_live_work_rosters(&["default".into()], before);
    });
    let rid = std::iter::from_fn(|| rig.wire.try_recv().ok())
        .find_map(|c| match c {
            Command::Rpc { id, method, .. } if method == "subagent.roster" => Some(id),
            _ => None,
        })
        .expect("subagent.roster");
    let task = |id: &str| json!({"subagent_id": id, "goal": "Scan", "status": "running", "started_at": 1.0});
    events(
        &rig,
        cx,
        vec![Event::Result {
            id: rid,
            result: Ok(json!({
                "sessions": [
                    {"session_id": "a", "subagents": 2, "background": 0, "tasks": [task("t1"), task("t2")]},
                    {"session_id": "b", "subagents": 1, "background": 0, "tasks": [task("t3")]},
                ]
            })),
        }],
    );
    sync(cx, rig.main);
    let counts = |cx: &TestAppContext| {
        ["a", "b"].map(|n| {
            pane(&rig, n, cx).read_with(cx, |ws, _| ws.workspace.composer.subagents.count())
        })
    };
    assert_eq!(
        counts(cx),
        [2, 1],
        "both panes see their own seeded subagents"
    );

    // Completing both subagents in non-front pane a via events clears a without touching b.
    events(
        &rig,
        cx,
        vec![
            Event::Notification {
                method: "event".into(),
                params: json!({"type": "subagent.start", "session_id": "rt:a", "payload": {"subagent_id": "t1", "goal": "Scan", "status": "running"}}),
            },
            Event::Notification {
                method: "event".into(),
                params: json!({"type": "subagent.start", "session_id": "rt:a", "payload": {"subagent_id": "t2", "goal": "Scan", "status": "running"}}),
            },
            Event::Notification {
                method: "event".into(),
                params: json!({"type": "subagent.complete", "session_id": "rt:a", "payload": {"subagent_id": "t1", "goal": "Scan", "status": "completed"}}),
            },
            Event::Notification {
                method: "event".into(),
                params: json!({"type": "subagent.complete", "session_id": "rt:a", "payload": {"subagent_id": "t2", "goal": "Scan", "status": "completed"}}),
            },
        ],
    );
    sync(cx, rig.main);
    assert_eq!(
        counts(cx),
        [0, 1],
        "pane a cleared by newer events while pane b stays 1"
    );
}

#[gpui::test]
fn split_back_pane_quote_jump_and_files_scope_hold(cx: &mut TestAppContext) {
    let window = divided(saved(&["a", "b"], 1, &[]), Edge::Right);
    let mut rig = launch(cx, "fin-quote-files", vec![window], true);
    cx.executor().allow_parking();
    resume(&mut rig, cx);
    cx.update_global::<Pcg, _>(|g, _| {
        for (name, dir) in [("a", "/synthetic/link-a"), ("b", "/synthetic/link-b")] {
            let t = g.0.tabs.iter_mut().find(|t| t.chat.stored == name).unwrap();
            t.chat.cwd = Some(dir.into());
            t.invalidate_pane();
        }
    });
    sync(cx, rig.main);
    let mut v = VisualTestContext::from_window(rig.main.into(), cx);
    rig.main
        .update(&mut v, |ws, w, cx| {
            crate::right_panel::open(ws, crate::right_panel::Tool::Files, w, cx);
        })
        .unwrap();
    let cwd = |v: &VisualTestContext| {
        rig.main
            .read_with(v, |ws, _| {
                ws.browser_pane.tools.scope().and_then(|s| s.cwd.clone())
            })
            .unwrap()
    };
    act(&mut v, rig.main, Act::SelectTab("b".into()));
    sync(&mut v, rig.main);
    assert_eq!(cwd(&v).as_deref(), Some("/synthetic/link-b"));
    act(&mut v, rig.main, Act::SelectTab("a".into()));
    sync(&mut v, rig.main);
    assert_eq!(cwd(&v).as_deref(), Some("/synthetic/link-a"));

    // While pane a is in front, trigger a quote jump in back pane b.
    let (a, b) = (pane(&rig, "a", &v), pane(&rig, "b", &v));
    let target = b.read_with(&v, |ws, _| ws.workspace.transcript.messages[0].id.clone());
    v.update(|w, cx| {
        b.update(cx, |ws, cx| {
            ws.handle_transcript_action_in(TranscriptAction::JumpToReply(target.clone()), w, cx);
        });
    });
    v.refresh().unwrap();
    v.run_until_parked();
    assert_eq!(
        b.read_with(&v, |ws, _| ws
            .workspace
            .transcript
            .selection
            .reply_highlight_target()
            .map(|s| s.to_string())),
        Some(target),
    );
    assert_eq!(
        a.read_with(&v, |ws, _| ws
            .workspace
            .transcript
            .selection
            .reply_highlight_target()),
        None,
    );
}
