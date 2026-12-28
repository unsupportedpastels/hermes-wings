use gpui::{BorrowAppContext, TestAppContext, VisualTestContext, WindowHandle};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use wings_composer::model::ComposerAction;
use wings_protocol::api::{Command, Event};
use wings_protocol::core::queue::BusyInputMode;
use wings_protocol::core::queue::detached_hold::state::{
    DetachedHoldAction, DetachedHoldVerb, DetachedHoldView, HoldCheck, HoldProgress,
};
use wings_protocol::core::{Client, Phase};

use super::{hold, is_queue_action};
use crate::globals::{ProtocolClientGlobal as Pcg, register_globals};
use crate::workspace::{ConnectionMode, WingsWorkspace};
use crate::{RuntimeOptions, install_test_guards};

fn canonical_workspace(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<WingsWorkspace>,
    VisualTestContext,
    UnboundedReceiver<Command>,
) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Connecting;
    c.event(Event::Notification {
        method: "event".into(),
        params: serde_json::json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.phase = Phase::Online;
    c.tabs[0].chat.id = "sess-1".into();
    c.tabs[0].chat.stored = "sess-1".into();
    c.tabs[0].chat.epoch = "ep-1".into();
    c.tabs[0].chat.seq = 1;
    c.tabs[0].chat.generation = 4;
    c.tabs[0].chat.busy = true;
    c.tabs[0].chat.hold_supported = true;
    c.tabs[0].busy_input_mode = Some(BusyInputMode::Queue);
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(c));
    });
    let win = cx.add_window(|w, cx| {
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        ws
    });
    let vcx = VisualTestContext::from_window(win.into(), cx);
    (win, vcx, rx)
}

fn drain_rpcs(rx: &mut UnboundedReceiver<Command>) -> Vec<(u64, String, serde_json::Value)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let Command::Rpc { id, method, params } = cmd {
            out.push((id, method, params));
        }
    }
    out
}

fn list_pending(cx: &mut TestAppContext, seq: u64, remaining_s: Option<f64>) {
    let mut held = serde_json::json!({
        "admission_id": "a-1", "status": "unknown", "execution_generation": 4, "text": "lost",
    });
    if let Some(left) = remaining_s {
        held["detached_hold"] = serde_json::json!({
            "first_detected_at": 100.0, "check_deadline_at": 130.0, "remaining_s": left,
        });
    }
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "session.info", "session_id": "sess-1", "replay_epoch": "ep-1", "seq": seq,
                "payload": {"pending": [
                    held, {"admission_id": "a-2", "status": "queued", "text": "next"},
                ]},
            }),
        });
    });
}

type Win = WindowHandle<WingsWorkspace>;

fn hold_view(win: &Win, vcx: &mut VisualTestContext) -> Option<DetachedHoldView> {
    win.update(vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        let items = &ws.workspace.composer.queued_messages;
        items.iter().find_map(|i| i.detached_hold.clone())
    })
    .unwrap()
}

fn press(win: &Win, vcx: &mut VisualTestContext, verb: DetachedHoldVerb) {
    let id = DetachedHoldAction::new(verb, "a-1").to_row_id();
    let action = ComposerAction::ToggleQueuedExpand(id);
    assert!(is_queue_action(&action));
    win.update(vcx, |ws, _, cx| assert!(ws.handle_queue_action(action, cx)))
        .unwrap();
}

#[gpui::test]
fn hold_pauses_alongside_queued_work_and_lifts_only_on_an_owner_frame(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = canonical_workspace(cx);
    list_pending(cx, 2, Some(20.0));
    let view = hold_view(&win, &mut vcx).unwrap();
    assert!(!view.remaining(std::time::Instant::now()).is_zero());
    win.update(&mut vcx, |ws, _, _| {
        let composer = &ws.workspace.composer;
        assert!(composer.queue_ui.paused);
        assert_eq!(composer.queued_messages.len(), 2);
        assert_eq!(composer.queued_messages[0].id, "a-1");
        assert!(composer.queued_messages[1].detached_hold.is_none());
    })
    .unwrap();
    list_pending(cx, 3, Some(0.0));
    let _ = drain_rpcs(&mut rx);

    for (reply, want) in [
        (
            Ok(serde_json::json!({"status": "unverified"})),
            HoldCheck::Unverified,
        ),
        (Ok(serde_json::json!({"status": "alive"})), HoldCheck::Idle),
        (Err("nope".to_owned()), HoldCheck::Failed),
        (Ok(serde_json::json!({"status": "dead"})), HoldCheck::Idle),
    ] {
        press(&win, &mut vcx, DetachedHoldVerb::CheckAgain);
        assert_eq!(
            hold_view(&win, &mut vcx).unwrap().check,
            HoldCheck::Checking
        );
        let sent = drain_rpcs(&mut rx);
        let (id, _, params) = sent
            .iter()
            .find(|(_, m, _)| m == "prompt.recheck_detached_hold")
            .unwrap();
        assert_eq!(params["execution_generation"], 4);
        cx.update(|cx| {
            cx.global_mut::<Pcg>().0.event(Event::Result {
                id: *id,
                result: reply,
            });
        });
        vcx.run_until_parked();
        assert_eq!(hold_view(&win, &mut vcx).unwrap().check, want);
    }

    // Discard is refused while held, then allowed once the owner releases the turn.
    let discard = ComposerAction::RemoveQueuedMessage("a-1".into());
    win.update(&mut vcx, |ws, _, cx| {
        ws.handle_queue_action(discard.clone(), cx)
    })
    .unwrap();
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .all(|(_, m, _)| m != "prompt.resolve_unknown")
    );
    list_pending(cx, 4, None);
    assert_eq!(hold_view(&win, &mut vcx), None);
    win.update(&mut vcx, |ws, _, cx| ws.handle_queue_action(discard, cx))
        .unwrap();
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .any(|(_, m, _)| m == "prompt.resolve_unknown")
    );
}

#[gpui::test]
fn compact_and_progress_controls_draw_and_never_write(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = canonical_workspace(cx);
    list_pending(cx, 2, Some(0.0));
    let _ = hold_view(&win, &mut vcx);
    let _ = drain_rpcs(&mut rx);
    press(&win, &mut vcx, DetachedHoldVerb::Collapse);
    assert!(hold_view(&win, &mut vcx).unwrap().compact);
    press(&win, &mut vcx, DetachedHoldVerb::Expand);
    assert!(!hold_view(&win, &mut vcx).unwrap().compact);

    press(&win, &mut vcx, DetachedHoldVerb::Inspect);
    vcx.run_until_parked();
    // No REST account in this fixture, so the read fails visibly instead of hanging.
    assert_eq!(
        hold_view(&win, &mut vcx).unwrap().progress,
        Some(HoldProgress::Failed)
    );
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("detached-hold-expired").is_some());
    assert!(vcx.debug_bounds("detached-hold-dialog").is_some());
    vcx.simulate_keystrokes("escape");
    assert_eq!(hold_view(&win, &mut vcx).unwrap().progress, None);
    assert!(drain_rpcs(&mut rx).is_empty());
}

#[test]
fn progress_request_is_a_scoped_read_of_the_newest_page() {
    let req = hold::progress_request("a b", "s/1").unwrap();
    assert_eq!(req.method, "GET");
    assert_eq!(req.path, "/api/sessions/s%2F1/messages");
    let query = req.query.unwrap();
    assert!(query.starts_with("profile=a%20b&") && query.contains("order=latest"));
    assert!(hold::progress_request("p", "..").is_none());
}

fn two_tab_pinned_workspace(
    cx: &mut TestAppContext,
) -> (Win, VisualTestContext, UnboundedReceiver<Command>, u64, u64) {
    install_test_guards();
    let (tx, mut rx) = unbounded_channel();
    let mut c = Client::new(tx);
    c.phase = Phase::Connecting;
    c.event(Event::Notification {
        method: "event".into(),
        params: serde_json::json!({
            "type": "gateway.ready",
            "payload": {"session_authority": true, "resumed_handshake": true},
        }),
    });
    c.phase = Phase::Online;
    let make_tab = |vid: u64, sid: &str, draft: &str| {
        let mut t = wings_protocol::core::Tab::new(vid);
        t.chat.id = sid.into();
        t.chat.stored = sid.into();
        t.chat.epoch = "ep-1".into();
        t.chat.seq = 1;
        t.chat.generation = 4;
        t.chat.busy = true;
        t.chat.hold_supported = true;
        t.busy_input_mode = Some(BusyInputMode::Queue);
        t.draft = draft.into();
        t
    };
    c.tabs = vec![
        make_tab(1, "sess-a", "draft-a"),
        make_tab(2, "sess-b", "draft-b"),
    ];
    c.selected = 0;
    while rx.try_recv().is_ok() {}
    cx.update(|cx| {
        register_globals(cx, RuntimeOptions::default(), None);
        cx.set_global(Pcg(c));
    });
    let win_b = cx.add_window(|w, cx| {
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 1);
        let mut ws = WingsWorkspace::new_for_options(RuntimeOptions::default(), w, cx);
        ws.connection_mode = ConnectionMode::Connected;
        ws.project_client_now(cx);
        let gen_id = ws.live.connection_generation;
        ws.live_draft = Some((gen_id, 2, "draft-b".into()));
        ws.live.multi_window_pinned = true;
        cx.update_global::<Pcg, _>(|g, _| g.0.selected = 0);
        ws
    });
    let vcx = VisualTestContext::from_window(win_b.into(), cx);
    (win_b, vcx, rx, 1, 2)
}

#[gpui::test]
fn recheck_and_progress_replies_keep_pinned_window_on_its_own_tab(cx: &mut TestAppContext) {
    let (win_b, mut vcx, mut rx, vid_a, _vid_b) = two_tab_pinned_workspace(cx);
    cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.selected = 1;
        c.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "session.info", "session_id": "sess-b", "replay_epoch": "ep-1", "seq": 2,
                "payload": {"pending": [{
                    "admission_id": "a-1", "status": "unknown", "execution_generation": 4,
                    "text": "lost", "detached_hold": {
                        "first_detected_at": 100.0, "check_deadline_at": 130.0, "remaining_s": 0.0,
                    },
                }]},
            }),
        });
        c.selected = 0;
    });
    let _ = drain_rpcs(&mut rx);

    press(&win_b, &mut vcx, DetachedHoldVerb::CheckAgain);
    let (rpc_id, _, _) = drain_rpcs(&mut rx)
        .into_iter()
        .find(|(_, m, _)| m == "prompt.recheck_detached_hold")
        .unwrap();
    cx.update(|cx| {
        cx.global_mut::<Pcg>().0.event(Event::Result {
            id: rpc_id,
            result: Ok(serde_json::json!({"status": "unverified"})),
        });
    });
    vcx.run_until_parked();
    win_b
        .update(&mut vcx, |ws, _, cx| {
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
            assert_eq!(ws.workspace.composer.text, "draft-b");
            assert_eq!(
                ws.workspace.composer.queued_messages[0]
                    .detached_hold
                    .as_ref()
                    .unwrap()
                    .check,
                HoldCheck::Unverified
            );
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[c.selected].view_id, vid_a);
        })
        .unwrap();

    press(&win_b, &mut vcx, DetachedHoldVerb::Inspect);
    vcx.run_until_parked();
    win_b
        .update(&mut vcx, |ws, _, cx| {
            assert_eq!(ws.workspace.active_session_id.as_deref(), Some("sess-b"));
            assert_eq!(ws.workspace.composer.text, "draft-b");
            assert_eq!(
                ws.workspace.composer.queued_messages[0]
                    .detached_hold
                    .as_ref()
                    .unwrap()
                    .progress,
                Some(HoldProgress::Failed)
            );
            let c = &cx.global::<Pcg>().0;
            assert_eq!(c.tabs[c.selected].view_id, vid_a);
        })
        .unwrap();
}

#[gpui::test]
fn typing_in_pinned_window_uses_displayed_tab_for_queue_capacity(cx: &mut TestAppContext) {
    let (win_b, mut vcx, _rx, _vid_a, _vid_b) = two_tab_pinned_workspace(cx);
    cx.update(|cx| {
        let a = &mut cx.global_mut::<Pcg>().0.tabs[0];
        for i in 0..wings_protocol::core::queue::MAX_QUEUED {
            a.queue
                .entries
                .push(wings_protocol::core::queue::QueuedPrompt {
                    id: format!("q-{i}"),
                    text: format!("msg {i}"),
                    ..Default::default()
                });
        }
    });
    win_b
        .update(&mut vcx, |ws, _, cx| {
            super::refresh_busy_steer_flag(ws, cx);
            assert!(!ws.workspace.composer.queue_ui.full);
        })
        .unwrap();
}

#[gpui::test]
fn legacy_hidden_echo_stays_masked_and_opaque_expand_id_never_rechecks(cx: &mut TestAppContext) {
    let (win, mut vcx, mut rx) = canonical_workspace(cx);
    list_pending(cx, 2, Some(0.0));
    let _ = drain_rpcs(&mut rx);

    let sub_id = cx.update(|cx| {
        let c = &mut cx.global_mut::<Pcg>().0;
        c.tabs[0].draft = "keep-draft".into();
        c.tabs[0].queue.canonical.rows.clear();
        assert!(c.submit_hidden("secret machine prompt".into()));
        let first = drain_rpcs(&mut rx).remove(0);
        let sub = first.2["submission_id"].as_str().unwrap().to_owned();
        c.event(Event::Result {
            id: first.0,
            result: Err("invalid params for prompt.submit: display_kind: extra".into()),
        });
        let retry = drain_rpcs(&mut rx).remove(0);
        assert_eq!(retry.2.get("display_kind"), None);
        c.event(Event::Notification {
            method: "event".into(),
            params: serde_json::json!({
                "type": "session.info", "session_id": "sess-1", "replay_epoch": "ep-1", "seq": 3,
                "payload": {"pending": [
                    {
                        "admission_id": "adm-hid", "input_id": sub, "status": "queued",
                        "text": "secret machine prompt", "controls": ["replace", "steer"],
                    },
                    {
                        "admission_id": "a-1", "status": "unknown", "execution_generation": 4,
                        "text": "lost", "detached_hold": {
                            "first_detected_at": 100.0, "check_deadline_at": 130.0, "remaining_s": 0.0,
                        },
                    },
                    {
                        "admission_id": "detached-hold:check:a-1", "status": "queued",
                        "text": "line 1\nline 2",
                    },
                ]},
            }),
        });
        sub
    });
    assert!(!sub_id.is_empty());
    let _ = drain_rpcs(&mut rx);

    win.update(&mut vcx, |ws, _, cx| {
        ws.project_client_now(cx);
        let hid = ws
            .workspace
            .composer
            .queued_messages
            .iter()
            .find(|i| i.id == "adm-hid")
            .unwrap();
        assert_eq!(
            hid.preview,
            wings_i18n::generated::strings::COMPOSER_HIDDEN_QUEUED
        );
        assert!(!hid.can_replace && !hid.can_expand);

        ws.handle_queue_action(ComposerAction::EditQueuedMessage("adm-hid".into()), cx);
        assert_eq!(ws.workspace.composer.text, "keep-draft");
        assert!(ws.workspace.composer.queue_ui.editing_id.is_none());

        let expand = ComposerAction::ToggleQueuedExpand(DetachedHoldAction::encode_queue_row_id(
            "detached-hold:check:a-1",
        ));
        assert!(ws.handle_queue_action(expand, cx));
        let row = ws
            .workspace
            .composer
            .queued_messages
            .iter()
            .find(|i| i.id == "detached-hold:check:a-1")
            .unwrap();
        assert!(row.expanded);
    })
    .unwrap();
    assert!(
        drain_rpcs(&mut rx)
            .iter()
            .all(|(_, m, _)| m != "prompt.recheck_detached_hold")
    );
}
