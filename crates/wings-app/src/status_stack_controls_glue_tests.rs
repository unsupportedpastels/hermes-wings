use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction as CA;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::status_stack::{
    BackgroundProcess, BackgroundState, PreviewArtifact, SessionControlGoal,
    SessionControlHeartbeat, SessionControlLoop, SessionControlSnapshot, SessionControlState,
    StatusStack,
};
use wings_protocol::core::{Client, Phase};

use super::*;
use crate::globals::register_globals;
use crate::{RuntimeOptions, install_test_guards};

/// Asks for the displayed chat's state, as expanding the stack does.
fn refresh(ws: &mut WingsWorkspace, cx: &mut Context<WingsWorkspace>) {
    if ws.connection_mode != ConnectionMode::Connected {
        return;
    }
    let displayed = displayed_view_id(ws);
    cx.update_global::<Pcg, _>(|g, _| {
        if let Some(ix) = displayed.and_then(|view| g.0.index_of(view)) {
            refresh_control_on_tab(&mut g.0, ix);
        }
    });
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(String, Value)> {
    drain_rpcs_with_ids(rx)
        .into_iter()
        .map(|(_, method, params)| (method, params))
        .collect()
}

fn drain_rpcs_with_ids(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn sample_stack(prefix: &str) -> StatusStack {
    StatusStack {
        background: vec![
            BackgroundProcess {
                id: format!("{prefix}-run"),
                title: "build".into(),
                state: BackgroundState::Running,
                exit_code: None,
                output: None,
            },
            BackgroundProcess {
                id: format!("{prefix}-done"),
                title: "lint".into(),
                state: BackgroundState::Done,
                exit_code: Some(0),
                output: None,
            },
        ],
        previews: vec![PreviewArtifact {
            id: format!("{prefix}-pv"),
            label: "index".into(),
            target: "index.html".into(),
            cwd: ".".into(),
        }],
        control: SessionControlState::showing(Some(SessionControlSnapshot {
            goal: Some(SessionControlGoal {
                title: "Goal".into(),
                status: "active".into(),
                turns_used: 0,
                max_turns: 3,
                ..SessionControlGoal::default()
            }),
            loop_ctl: Some(SessionControlLoop {
                prompt: "Loop".into(),
                status: "paused".into(),
                mode: "interval".into(),
                interval_seconds: 10,
                ticks_fired: 1,
                times: 2,
                ..SessionControlLoop::default()
            }),
            heartbeat: Some(SessionControlHeartbeat {
                prompt: "Beat".into(),
                status: "active".into(),
                interval_seconds: 30,
                fire_count: 0,
                ..SessionControlHeartbeat::default()
            }),
        })),
        ..StatusStack::default()
    }
}

fn pinned_two_tab_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
    u64,
    u64,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut client = Client::new(tx);
    client.phase = Phase::Online;
    client.tabs[0].chat.id = "sess-a".into();
    client.tabs[0].chat.status_stack = sample_stack("a");
    client.new_tab();
    client.tabs[1].chat.id = "sess-b".into();
    client.tabs[1].chat.status_stack = sample_stack("b");
    let vid_a = client.tabs[0].view_id;
    let vid_b = client.tabs[1].view_id;
    client.selected = 0;
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(client));
    });
    let win = cx.add_window(|w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1);
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, vid_b, String::new()));
        ws.live.multi_window_pinned = true;
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
        ws
    });
    // Showing the chat reads its state once; the gateway answers.
    let opened = drain_rpcs(&mut rx);
    let reads = opened.iter().filter(|(m, _)| m == "session.control.read");
    assert_eq!(reads.count(), 1);
    cx.update(|cx| {
        let stack = &mut cx.global_mut::<Pcg>().0.tabs[1].chat.status_stack;
        stack.apply_control_snapshot(&json!({ "control": {
            "goal": { "title": "Goal", "status": "active", "max_turns": 3 },
            "loop": { "prompt": "Loop", "status": "paused", "interval_seconds": 10 },
            "heartbeat": { "prompt": "Beat", "status": "active", "interval_seconds": 60 },
        } }));
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx, vid_a, vid_b)
}

#[gpui::test]
fn controls_target_pinned_displayed_view_and_restore_client_selected(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, vid_a, _vid_b) = pinned_two_tab_workspace(cx);
    let res = win.update(&mut vcx, |ws, w, cx| {
        assert!(!ws.handle_status_stack_control_action(
            &CA::ToggleQueuedExpand("q-1".into()),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::stop_background_process("a-run"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::dismiss_background_process("b-run"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.destroy"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::stop_background_process(""),
            Some(w),
            cx
        ));

        assert!(ws.handle_status_stack_control_action(
            &CA::stop_background_process("b-run"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::dismiss_background_process("b-done"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::dismiss_preview_artifact("b-pv"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.pause"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("loop.resume"),
            Some(w),
            cx
        ));

        let mut window: Option<&mut Window> = Some(w);
        let mut matched = false;
        match CA::ToggleTodos {
            act if ws.handle_status_stack_control_action(&act, window.as_deref_mut(), cx) => {
                matched = true;
            }
            CA::ToggleTodos => assert!(window.is_some()),
            _ => {}
        }
        assert!(!matched);
    });
    assert!(res.is_ok());

    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(
        rpcs,
        vec![
            (
                "process.kill".into(),
                json!({
                    "process_id": "b-run",
                    "session_id": "sess-b",
                    "profile": "default",
                }),
            ),
            (
                "session.control".into(),
                json!({
                    "action": "goal.pause",
                    "args": {},
                    "session_id": "sess-b",
                    "profile": "default",
                }),
            ),
        ]
    );
    cx.update(|cx| {
        let c = &cx.global::<Pcg>().0;
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
        assert!(c.tabs[0].chat.status_stack.dismissed_background.is_empty());
        assert!(
            c.tabs[1]
                .chat
                .status_stack
                .dismissed_background
                .contains("b-done")
        );
        assert!(
            c.tabs[1]
                .chat
                .status_stack
                .dismissed_previews
                .contains("b-pv")
        );
        assert_eq!(
            c.tabs[1]
                .chat
                .status_stack
                .control
                .pending_action
                .as_deref(),
            Some("goal.pause")
        );
    });
}

#[gpui::test]
fn toggle_stack_refreshes_control_on_expand_only_and_guards_closed_view(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, vid_a, _vid_b) = pinned_two_tab_workspace(cx);
    let res = win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
        assert!(ws.workspace.composer.status_stack_expanded);
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
        assert!(!ws.workspace.composer.status_stack_expanded);
        // The unanswered read is shared.
        refresh(ws, cx);
    });
    assert!(res.is_ok());

    let methods = drain_rpcs(&mut rx);
    assert_eq!(
        methods,
        vec![
            (
                "process.list".into(),
                json!({ "session_id": "sess-b", "profile": "default" }),
            ),
            (
                "session.control.read".into(),
                json!({ "session_id": "sess-b", "profile": "default" }),
            ),
        ]
    );

    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
        c.tabs[1].chat.status_stack.control.unsupported = true;
    });
    let res = win.update(&mut vcx, |ws, w, cx| {
        refresh(ws, cx);
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, 999_999, String::new()));
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
        refresh(ws, cx);
    });
    assert!(res.is_ok());
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn refresh_skips_while_pending_and_stale_read_blocks_duplicate_mutation(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, vid_a, _vid_b) = pinned_two_tab_workspace(cx);
    // Mark tab B busy to verify snapshot/protected gating even while a turn is active.
    cx.update(|cx| cx.global_mut::<Pcg>().0.tabs[1].chat.busy = true);

    // 1. Expand emits process.list + session.control.read.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
    })
    .unwrap();
    let expand_rpcs = drain_rpcs_with_ids(&mut rx);
    let read_id = expand_rpcs
        .iter()
        .find(|(_, m, _)| m == "session.control.read")
        .map(|(id, _, _)| *id)
        .expect("session.control.read emitted");

    // 2. Click goal.pause before the read returns; subsequent refresh and re-expand skip read.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.pause"),
            Some(w),
            cx
        ));
        refresh(ws, cx);
        // Collapse then re-expand: emits process.list only, never session.control.read.
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
    })
    .unwrap();
    let pending_rpcs = drain_rpcs_with_ids(&mut rx);
    assert!(
        !pending_rpcs
            .iter()
            .any(|(_, m, _)| m == "session.control.read")
    );
    let run_id = pending_rpcs
        .iter()
        .find(|(_, m, _)| m == "session.control")
        .map(|(id, _, _)| *id)
        .expect("session.control emitted");

    // 3. Stale pre-Pause read returns (even moving active -> waiting) after Pause was sent.
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: read_id,
            result: Ok(json!({
                "control": {
                    "goal": { "title": "Goal", "status": "waiting" },
                    "loop": { "prompt": "Loop", "status": "paused" }
                }
            })),
        });
        assert_eq!(c.tabs[c.selected].view_id, vid_a);
    });

    // 4. The unanswered Pause still blocks duplicate goal.pause, loop.resume, and refresh.
    win.update(&mut vcx, |ws, w, cx| {
        refresh(ws, cx);
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.pause"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("loop.resume"),
            Some(w),
            cx
        ));
    })
    .unwrap();
    assert!(drain_rpcs(&mut rx).is_empty());

    // 5. Real goal.pause reply settles the mutation and unlocks goal.resume + refresh.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: run_id,
            result: Ok(json!({
                "control": {
                    "goal": { "title": "Goal", "status": "paused" }
                }
            })),
        });
    });
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.resume"),
            Some(w),
            cx
        ));
    })
    .unwrap();
    let resume_rpcs = drain_rpcs_with_ids(&mut rx);
    assert_eq!(resume_rpcs.len(), 1);
    assert_eq!(resume_rpcs[0].1, "session.control");
    assert_eq!(resume_rpcs[0].2["action"], "goal.resume");
    let resume_id = resume_rpcs[0].0;

    // 6. Failed mutation lets refresh work again immediately.
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: resume_id,
            result: Err("denied".into()),
        });
    });
    win.update(&mut vcx, |ws, _w, cx| {
        refresh(ws, cx);
    })
    .unwrap();
    let after_err = drain_rpcs(&mut rx);
    assert_eq!(after_err.len(), 1);
    assert_eq!(after_err[0].0, "session.control.read");
}

#[gpui::test]
fn offline_and_fixture_modes_never_send_control_rpcs(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, _, _) = pinned_two_tab_workspace(cx);
    let res = win.update(&mut vcx, |ws, w, cx| {
        ws.connection_mode = ConnectionMode::Disconnected;
        refresh(ws, cx);
        assert!(ws.handle_status_stack_control_action(
            &CA::stop_background_process("b-run"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("heartbeat.pause"),
            Some(w),
            cx
        ));
        assert!(ws.handle_status_stack_control_action(
            &CA::dismiss_teammate_wait("missing-id"),
            Some(w),
            cx
        ));
    });
    assert!(res.is_ok());
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[gpui::test]
fn late_pre_pause_read_after_run_reply_keeps_paused_and_resume(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx, _, _) = pinned_two_tab_workspace(cx);
    let find_rpc = |rpcs: &[(u64, String, Value)], want: &str| {
        rpcs.iter()
            .find(|(_, m, _)| m == want)
            .map(|(id, _, _)| *id)
            .expect(want)
    };
    let goal_status = |ws: &crate::workspace::WingsWorkspace| {
        ws.workspace
            .composer
            .status_stack
            .control
            .snapshot
            .as_ref()
            .and_then(|s| s.goal.as_ref())
            .map(|g| g.status.clone())
    };
    let project = |win: WindowHandle<crate::workspace::WingsWorkspace>,
                   vcx: &mut VisualTestContext| {
        win.update(vcx, |ws, _, cx| {
            let tab = &cx.global::<Pcg>().0.tabs[1];
            crate::status_stack_glue::sync_status_stack(tab, &mut ws.workspace.composer);
            let ctl = &ws.workspace.composer.status_stack.control;
            (goal_status(ws), ctl.error.clone(), ctl.unsupported)
        })
        .unwrap()
    };

    // 1. Expand starts read, Pause starts run, run returns `paused`, older read returns `waiting`.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(&CA::ToggleStatusStack, Some(w), cx));
    })
    .unwrap();
    let read_id = find_rpc(&drain_rpcs_with_ids(&mut rx), "session.control.read");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.pause"),
            Some(w),
            cx
        ));
    })
    .unwrap();
    let run_id = find_rpc(&drain_rpcs_with_ids(&mut rx), "session.control");
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: run_id,
            result: Ok(json!({ "control": { "goal": { "title": "Goal", "status": "paused" } } })),
        });
        c.event(Event::Result {
            id: read_id,
            result: Ok(json!({ "control": { "goal": { "title": "Goal", "status": "waiting" } } })),
        });
    });
    assert_eq!(project(win, &mut vcx), (Some("paused".into()), None, false));

    // 2. Older read returning Err(...) after a successful run also preserves `paused` / `Resume`.
    win.update(&mut vcx, |ws, _, cx| {
        refresh(ws, cx);
    })
    .unwrap();
    let read_err_id = find_rpc(&drain_rpcs_with_ids(&mut rx), "session.control.read");
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.pause"),
            Some(w),
            cx
        ));
    })
    .unwrap();
    let run_id_2 = find_rpc(&drain_rpcs_with_ids(&mut rx), "session.control");
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.event(Event::Result {
            id: run_id_2,
            result: Ok(json!({ "control": { "goal": { "title": "Goal", "status": "paused" } } })),
        });
        c.event(Event::Result {
            id: read_err_id,
            result: Err("stale network error".into()),
        });
    });
    assert_eq!(project(win, &mut vcx), (Some("paused".into()), None, false));
    // Resume action succeeds cleanly while state stays paused.
    win.update(&mut vcx, |ws, w, cx| {
        assert!(ws.handle_status_stack_control_action(
            &CA::run_session_control("goal.resume"),
            Some(w),
            cx
        ));
    })
    .unwrap();
    let rpcs = drain_rpcs(&mut rx);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0].1["action"], "goal.resume");
}

#[test]
fn goal_continuation_errors_match_the_shared_strings() {
    use wings_i18n::generated::strings;
    use wings_protocol::core::control_continuation as cont;
    assert_eq!(
        cont::CONTINUATION_FAILED,
        strings::STATUS_STACK_CONTROL_CONTINUATION_FAILED
    );
    assert_eq!(
        cont::CONTINUATION_BUSY,
        strings::STATUS_STACK_CONTROL_CONTINUATION_BUSY
    );
}
